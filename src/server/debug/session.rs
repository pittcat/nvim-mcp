//! Session-scoped ownership for debug resources (KTD3, KTD4).
//!
//! Connections are shared between sessions, but traces, snapshots, sandboxes
//! and jobs are private to the session that created them. A server clone (for
//! example an HTTP session that is resumed) keeps the same records; a new HTTP
//! session gets a new table.
//!
//! Records refer to a connection through [`ConnectionRef`], which stores the
//! connection generation. A handle made for an earlier connection to the same
//! address stops resolving once that connection is replaced.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use dashmap::DashMap;
use rmcp::ErrorData as McpError;
use tokio::sync::Mutex as AsyncMutex;

use super::artifacts::ArtifactStore;
use super::bisect::BisectJob;
use super::live::LiveGrant;
use super::recording::{RecordingSession, invalidate_all_recordings, invalidate_recording};
use super::recovery::{DirectoryIdentity, OrphanGrant, compute_grant_digest, random_hex};
use super::sandbox::{CleanupReport, Sandbox, SandboxSpec, UiBackend};
use super::snapshot::Snapshot;
use super::terminal::TerminalHandle;
use crate::neovim::ui::UiRuntime;

/// Idle time after which a record is released.
pub const IDLE_EXPIRY: Duration = Duration::from_secs(15 * 60);
/// Total bytes of snapshots a session may hold.
pub const SESSION_BUDGET_BYTES: usize = 16 * 1024 * 1024;
/// Grace period after a trace duration before the handle is marked expired.
pub const TRACE_GRACE: Duration = Duration::from_secs(30);
/// How long the Lua side keeps a stopped trace before releasing it.
pub const TRACE_RETENTION: Duration = Duration::from_secs(60);
/// How long a closed sandbox record stays listed before it is removed.
pub const CLOSED_RETENTION: Duration = Duration::from_secs(5 * 60);
/// Lifetime of a session-bound orphan cleanup digest issued by `list_orphans`.
pub const ORPHAN_GRANT_TTL_MS: u64 = 5 * 60 * 1000;

/// Identifies one connection generation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectionRef {
    pub connection_id: String,
    pub generation: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TraceState {
    Active,
    Stopped,
    Expired,
    /// The target connection went away before the trace was stopped.
    Detached,
}

impl TraceState {
    pub fn as_str(self) -> &'static str {
        match self {
            TraceState::Active => "active",
            TraceState::Stopped => "stopped",
            TraceState::Expired => "expired",
            TraceState::Detached => "detached",
        }
    }
}

#[derive(Clone)]
pub struct TraceHandle {
    pub id: String,
    pub connection: ConnectionRef,
    pub target: Option<String>,
    pub started_at: String,
    pub duration_ms: u64,
    pub retention_ms: u64,
    pub capacity: usize,
    pub events: Vec<String>,
    pub state: TraceState,
    /// Session clock value when the trace was started.
    pub(crate) started_ms: u64,
    /// Session clock value when the trace stopped/expired; the record is
    /// finally removed after [`TRACE_RETENTION`].
    pub(crate) stopped_ms: Option<u64>,
}

impl TraceHandle {
    pub fn describe(&self) -> serde_json::Value {
        serde_json::json!({
            "trace_id": self.id,
            "connection_id": self.connection.connection_id,
            "generation": self.connection.generation,
            "target": self.target,
            "started_at": self.started_at,
            "duration_ms": self.duration_ms,
            "capacity": self.capacity,
            "events": self.events,
            "state": self.state.as_str(),
            "retention_ms": self.retention_ms,
        })
    }
}

pub struct SandboxHandle {
    pub id: String,
    pub spec: SandboxSpec,
    pub created_at: String,
    pub last_used_ms: AtomicU64,
    /// Digest of the configuration the caller confirmed when the experiment
    /// was created; actions that alter the executed configuration must match
    /// it or ask for a new confirmation.
    pub confirmed_digest: Option<String>,
    /// Cancellation signal kept outside `inner` so destroy/expiry can wake a
    /// blocked wait before waiting for the experiment operation lock (KTD9).
    pub ui: Arc<UiRuntime>,
    /// Terminal ownership kept outside `inner` so observe/recover/resize/capture
    /// can proceed while a run holds the experiment operation lock (KTD9).
    pub terminal: Option<Arc<TerminalHandle>>,
    pub inner: AsyncMutex<SandboxInner>,
}

pub struct SandboxInner {
    pub sandbox: Option<Sandbox>,
    pub status: SandboxStatus,
    pub cleanup: Option<CleanupReport>,
    pub last_error: Option<String>,
    /// Session clock value when the sandbox was closed.
    pub closed_ms: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SandboxStatus {
    Starting,
    Ready,
    Running,
    Closing,
    Closed,
    CleanupFailed,
    /// The sandbox exceeded its idle lifetime and was reclaimed.
    Expired,
}

impl SandboxStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            SandboxStatus::Starting => "starting",
            SandboxStatus::Ready => "ready",
            SandboxStatus::Running => "running",
            SandboxStatus::Closing => "closing",
            SandboxStatus::Closed => "closed",
            SandboxStatus::CleanupFailed => "cleanup_failed",
            SandboxStatus::Expired => "expired",
        }
    }
}

/// What a session reaper released.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ReapReport {
    pub expired_traces: Vec<String>,
    pub removed_traces: Vec<String>,
    pub removed_snapshots: Vec<String>,
    pub destroyed_sandboxes: Vec<String>,
    pub removed_sandboxes: Vec<String>,
    pub removed_jobs: Vec<String>,
    pub revoked_live: Vec<String>,
    pub invalidated_recordings: Vec<String>,
}

impl ReapReport {
    pub fn is_empty(&self) -> bool {
        self.expired_traces.is_empty()
            && self.removed_traces.is_empty()
            && self.removed_snapshots.is_empty()
            && self.destroyed_sandboxes.is_empty()
            && self.removed_sandboxes.is_empty()
            && self.removed_jobs.is_empty()
            && self.revoked_live.is_empty()
            && self.invalidated_recordings.is_empty()
    }
}

#[derive(Debug, Clone)]
struct OrphanGrantState {
    digest: String,
    grant: OrphanGrant,
    expires_at_ms: u64,
}

pub struct DebugSession {
    id: String,
    /// Session-local secret used to bind orphan cleanup digests to this
    /// session; never persisted or shared with another session.
    orphan_secret: String,
    epoch: Instant,
    counter: AtomicU64,
    snapshot_bytes: AtomicUsize,
    traces: DashMap<String, TraceHandle>,
    snapshots: DashMap<String, Arc<Snapshot>>,
    sandboxes: DashMap<String, Arc<SandboxHandle>>,
    orphan_grants: DashMap<String, OrphanGrantState>,
    jobs: DashMap<String, Arc<BisectJob>>,
    job_handles: DashMap<String, tokio::task::JoinHandle<()>>,
    live_grants: DashMap<String, Arc<LiveGrant>>,
    recordings: DashMap<String, Arc<RecordingSession>>,
    /// Image evidence owned by this MCP session (KTD9).
    pub artifacts: Arc<ArtifactStore>,
    /// Experiment identifiers destroyed in this session, used to report a
    /// closed experiment without leaking other sessions' identifiers.
    closed_sandboxes: DashMap<String, ()>,
}

impl Drop for DebugSession {
    fn drop(&mut self) {
        // A session may be dropped by the HTTP transport when its
        // connection closes. Cancel background searches, abort their tasks
        // and drop sandbox handles so their children and directories are
        // released even when no explicit shutdown ran.
        for entry in self.jobs.iter() {
            entry.value().cancel();
        }
        for entry in self.job_handles.iter() {
            entry.value().abort();
        }
        for entry in self.live_grants.iter() {
            entry.value().mark_revoked("mcp session dropped");
        }
        invalidate_all_recordings(&self.recordings, "mcp session dropped");
        self.orphan_grants.clear();
    }
}

impl std::fmt::Debug for DebugSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DebugSession")
            .field("id", &self.id)
            .field("traces", &self.traces.len())
            .field("snapshots", &self.snapshots.len())
            .field("sandboxes", &self.sandboxes.len())
            .field("jobs", &self.jobs.len())
            .field("live_grants", &self.live_grants.len())
            .field("recordings", &self.recordings.len())
            .field("images", &self.artifacts.len())
            .finish()
    }
}

impl DebugSession {
    /// Create a session with an empty record table.
    pub fn new() -> Arc<Self> {
        static INSTANCE: AtomicU64 = AtomicU64::new(0);
        let seed = format!(
            "{}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or_default(),
            INSTANCE.fetch_add(1, Ordering::Relaxed)
        );
        let id = crate::server::core::b3sum(&seed)[..8].to_string();

        let session_id_for_artifacts = id.clone();
        let session = Arc::new(Self {
            orphan_secret: random_hex(32),
            id,
            epoch: Instant::now(),
            counter: AtomicU64::new(0),
            snapshot_bytes: AtomicUsize::new(0),
            traces: DashMap::new(),
            snapshots: DashMap::new(),
            sandboxes: DashMap::new(),
            orphan_grants: DashMap::new(),
            jobs: DashMap::new(),
            job_handles: DashMap::new(),
            live_grants: DashMap::new(),
            recordings: DashMap::new(),
            artifacts: Arc::new(ArtifactStore::new(session_id_for_artifacts)),
            closed_sandboxes: DashMap::new(),
        });

        // The reaper only keeps a weak reference, so it ends with the session.
        // Without a runtime (plain unit tests) records are reaped lazily.
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            let weak = Arc::downgrade(&session);
            handle.spawn(async move {
                loop {
                    tokio::time::sleep(Duration::from_secs(30)).await;
                    let Some(session) = weak.upgrade() else {
                        break;
                    };
                    session.reap_idle().await;
                }
            });
        }

        session
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn next_id(&self, prefix: &str) -> String {
        format!(
            "{prefix}-{:04}",
            self.counter.fetch_add(1, Ordering::Relaxed) + 1
        )
    }

    fn elapsed_ms(&self) -> u64 {
        self.epoch.elapsed().as_millis() as u64
    }

    /// Milliseconds since the session was created; the session's clock for
    /// idle accounting.
    pub fn now_ms(&self) -> u64 {
        self.elapsed_ms()
    }

    // ----- traces -----

    pub fn insert_trace(&self, handle: TraceHandle) {
        self.traces.insert(handle.id.clone(), handle);
    }

    /// Read a copy of a trace handle, so callers never hold the table across
    /// an await point.
    pub fn trace(&self, trace_id: &str) -> Option<TraceHandle> {
        self.traces.get(trace_id).map(|entry| entry.value().clone())
    }

    /// Change the state of a trace and record when it stopped. Returns false
    /// when the trace is unknown.
    pub fn set_trace_state(&self, trace_id: &str, state: TraceState, now_ms: u64) -> bool {
        match self.traces.get_mut(trace_id) {
            Some(mut handle) => {
                handle.state = state;
                if state != TraceState::Active && handle.stopped_ms.is_none() {
                    handle.stopped_ms = Some(now_ms);
                }
                true
            }
            None => false,
        }
    }

    pub fn remove_trace(&self, trace_id: &str) -> bool {
        self.traces.remove(trace_id).is_some()
    }

    pub fn list_traces(&self) -> Vec<serde_json::Value> {
        self.traces
            .iter()
            .map(|entry| entry.value().describe())
            .collect()
    }

    /// Mark traces of a connection as detached. The Lua side removes its
    /// observers when the trace expires or the connection cleanup runs.
    pub fn detach_traces(&self, connection_id: &str) -> Vec<String> {
        let now = self.elapsed_ms();
        let mut detached = Vec::new();
        for mut entry in self.traces.iter_mut() {
            if entry.connection.connection_id == connection_id
                && matches!(entry.state, TraceState::Active | TraceState::Stopped)
            {
                entry.state = TraceState::Detached;
                if entry.stopped_ms.is_none() {
                    entry.stopped_ms = Some(now);
                }
                detached.push(entry.id.clone());
            }
        }
        detached
    }

    // ----- snapshots -----

    /// Bytes currently held by snapshots.
    pub fn snapshot_bytes(&self) -> usize {
        self.snapshot_bytes.load(Ordering::SeqCst)
    }

    /// Reserve budget for a snapshot. Fails when the session budget is exceeded.
    pub fn reserve_snapshot_bytes(&self, bytes: usize) -> Result<(), McpError> {
        let mut current = self.snapshot_bytes.load(Ordering::SeqCst);
        loop {
            if current + bytes > SESSION_BUDGET_BYTES {
                return Err(McpError::invalid_request(
                    format!(
                        "session snapshot budget exceeded: {current} of {SESSION_BUDGET_BYTES} bytes in use, {bytes} more requested"
                    ),
                    Some(serde_json::json!({
                        "error_type": "snapshot_budget_exceeded",
                        "in_use_bytes": current,
                        "budget_bytes": SESSION_BUDGET_BYTES,
                    })),
                ));
            }
            match self.snapshot_bytes.compare_exchange(
                current,
                current + bytes,
                Ordering::SeqCst,
                Ordering::SeqCst,
            ) {
                Ok(_) => return Ok(()),
                Err(actual) => current = actual,
            }
        }
    }

    /// Store a snapshot, reserving its bytes first. A snapshot that does not
    /// fit the session budget is refused and not stored, so the byte counter
    /// always matches the stored snapshots.
    pub fn insert_snapshot(&self, snapshot: Arc<Snapshot>) -> Result<(), McpError> {
        self.reserve_snapshot_bytes(snapshot.bytes)?;
        self.snapshots.insert(snapshot.id.clone(), snapshot);
        Ok(())
    }

    pub fn snapshot(&self, snapshot_id: &str) -> Option<Arc<Snapshot>> {
        self.snapshots
            .get(snapshot_id)
            .map(|entry| Arc::clone(entry.value()))
    }

    pub fn list_snapshots(&self) -> Vec<serde_json::Value> {
        let mut list: Vec<_> = self
            .snapshots
            .iter()
            .map(|entry| entry.value().describe())
            .collect();
        list.sort_by(|a, b| a["id"].as_str().cmp(&b["id"].as_str()));
        list
    }

    /// Delete a snapshot. Deleting twice is a no-op and reports false.
    pub fn delete_snapshot(&self, snapshot_id: &str) -> bool {
        match self.snapshots.remove(snapshot_id) {
            Some((_, snapshot)) => {
                self.snapshot_bytes
                    .fetch_sub(snapshot.bytes, Ordering::SeqCst);
                true
            }
            None => false,
        }
    }

    // ----- sandboxes -----

    pub fn insert_sandbox(&self, handle: Arc<SandboxHandle>) {
        self.closed_sandboxes.remove(&handle.id);
        self.sandboxes.insert(handle.id.clone(), handle);
    }

    /// Whether this session destroyed the named experiment.
    pub fn is_closed_sandbox(&self, experiment_id: &str) -> bool {
        self.closed_sandboxes.contains_key(experiment_id)
    }

    pub fn sandbox(&self, experiment_id: &str) -> Option<Arc<SandboxHandle>> {
        self.sandboxes
            .get(experiment_id)
            .map(|entry| Arc::clone(entry.value()))
    }

    /// Return an active sandbox whose backend exposes screen resources.
    /// Temporary experiments and closed/expired records are excluded.
    pub fn managed_sandbox(&self, experiment_id: &str) -> Option<Arc<SandboxHandle>> {
        let handle = self.sandbox(experiment_id)?;
        if !matches!(
            handle.spec.ui_backend(),
            UiBackend::Persistent | UiBackend::Pty | UiBackend::Kitty
        ) {
            return None;
        }
        let alive = match handle.inner.try_lock() {
            Ok(inner) => {
                inner.sandbox.is_some()
                    && matches!(
                        inner.status,
                        SandboxStatus::Starting | SandboxStatus::Ready | SandboxStatus::Running
                    )
            }
            // A running tool call holds the lock; the sandbox is still alive.
            Err(_) => true,
        };
        alive.then_some(handle)
    }

    /// Describe active managed experiments for resource listing/templates.
    pub fn managed_sandbox_ids(&self) -> Vec<(String, UiBackend)> {
        let mut ids: Vec<(String, UiBackend)> = self
            .sandboxes
            .iter()
            .filter_map(|entry| {
                let handle = entry.value();
                let backend = handle.spec.ui_backend();
                if !matches!(
                    backend,
                    UiBackend::Persistent | UiBackend::Pty | UiBackend::Kitty
                ) {
                    return None;
                }
                let alive = match handle.inner.try_lock() {
                    Ok(inner) => {
                        inner.sandbox.is_some()
                            && matches!(
                                inner.status,
                                SandboxStatus::Starting
                                    | SandboxStatus::Ready
                                    | SandboxStatus::Running
                            )
                    }
                    Err(_) => true,
                };
                alive.then(|| (handle.id.clone(), backend))
            })
            .collect();
        ids.sort_by(|a, b| a.0.cmp(&b.0));
        ids
    }

    pub fn remove_sandbox(&self, experiment_id: &str) -> Option<Arc<SandboxHandle>> {
        let removed = self
            .sandboxes
            .remove(experiment_id)
            .map(|(_, handle)| handle);
        if removed.is_some() {
            if self.closed_sandboxes.len() >= 256 {
                self.closed_sandboxes.clear();
            }
            self.closed_sandboxes.insert(experiment_id.to_string(), ());
        }
        removed
    }

    pub fn list_sandboxes(&self) -> Vec<serde_json::Value> {
        let now = self.elapsed_ms();
        let mut list: Vec<_> = self
            .sandboxes
            .iter()
            .map(|entry| {
                let handle = entry.value();
                let status = handle
                    .inner
                    .try_lock()
                    .map(|inner| inner.status)
                    .unwrap_or(SandboxStatus::Running);
                let ttl_ms = handle.spec.ttl_ms();
                let last_used = handle.last_used_ms.load(Ordering::SeqCst);
                let alive = matches!(
                    status,
                    SandboxStatus::Starting | SandboxStatus::Ready | SandboxStatus::Running
                );
                let remaining_ms = if alive {
                    last_used.saturating_add(ttl_ms).saturating_sub(now)
                } else {
                    0
                };
                serde_json::json!({
                    "experiment_id": handle.id,
                    "mode": handle.spec.mode,
                    "label": handle.spec.label,
                    "created_at": handle.created_at,
                    "status": status.as_str(),
                    "ttl_ms": ttl_ms,
                    "remaining_ms": remaining_ms,
                    "expired": status == SandboxStatus::Expired,
                    "reclaimed": matches!(status, SandboxStatus::Expired | SandboxStatus::Closed | SandboxStatus::CleanupFailed),
                    "network_allowed": handle.spec.allow_network(),
                })
            })
            .collect();
        list.sort_by(|a, b| {
            a["experiment_id"]
                .as_str()
                .cmp(&b["experiment_id"].as_str())
        });
        list
    }

    // ----- orphan recovery grants -----

    /// Issue a short-lived digest bound to this session, the listed directory
    /// identity and the exact ownership record bytes.
    pub fn issue_orphan_grant(
        &self,
        candidate_id: String,
        directory_name: String,
        directory_identity: DirectoryIdentity,
        record_digest: String,
    ) -> (String, u64) {
        let now = self.elapsed_ms();
        let expires_at_ms = now.saturating_add(ORPHAN_GRANT_TTL_MS);
        let digest = compute_grant_digest(
            &self.orphan_secret,
            &candidate_id,
            expires_at_ms,
            directory_identity,
            &record_digest,
        );
        let grant = OrphanGrant {
            candidate_id: candidate_id.clone(),
            directory_name,
            directory_identity,
            record_digest,
        };
        self.orphan_grants.insert(
            candidate_id,
            OrphanGrantState {
                digest: digest.clone(),
                grant,
                expires_at_ms,
            },
        );
        (digest, ORPHAN_GRANT_TTL_MS)
    }

    /// Atomically consume a matching grant. A wrong digest does not consume
    /// the grant; a matching digest is removed so concurrent cleanups of the
    /// same candidate can succeed at most once.
    pub fn take_orphan_grant(
        &self,
        candidate_id: &str,
        digest: &str,
        now_ms: u64,
    ) -> Result<OrphanGrant, (&'static str, String)> {
        loop {
            let Some(entry) = self.orphan_grants.get(candidate_id) else {
                return Err((
                    "unknown_candidate",
                    "candidate digest is unknown, expired or already used; run list_orphans again"
                        .to_string(),
                ));
            };
            if entry.digest != digest {
                return Err((
                    "digest_mismatch",
                    "cleanup_digest does not match the listed candidate".to_string(),
                ));
            }
            if now_ms > entry.expires_at_ms {
                drop(entry);
                self.orphan_grants
                    .remove_if(candidate_id, |_, state| state.digest == digest);
                return Err((
                    "digest_expired",
                    "cleanup digest expired; run list_orphans again".to_string(),
                ));
            }
            drop(entry);
            if let Some((_, taken)) = self
                .orphan_grants
                .remove_if(candidate_id, |_, state| state.digest == digest)
            {
                if now_ms > taken.expires_at_ms {
                    return Err((
                        "digest_expired",
                        "cleanup digest expired; run list_orphans again".to_string(),
                    ));
                }
                return Ok(taken.grant);
            }
        }
    }

    // ----- jobs -----

    pub fn insert_job(&self, job: Arc<BisectJob>) {
        self.jobs.insert(job.id.clone(), job);
    }

    pub fn job(&self, job_id: &str) -> Option<Arc<BisectJob>> {
        self.jobs.get(job_id).map(|entry| Arc::clone(entry.value()))
    }

    pub fn remove_job(&self, job_id: &str) -> bool {
        self.jobs.remove(job_id).is_some()
    }

    pub fn insert_job_handle(&self, job_id: &str, handle: tokio::task::JoinHandle<()>) {
        self.job_handles.insert(job_id.to_string(), handle);
    }

    pub fn take_job_handle(&self, job_id: &str) -> Option<tokio::task::JoinHandle<()>> {
        self.job_handles.remove(job_id).map(|(_, handle)| handle)
    }

    /// Ask every background job of this session to stop.
    pub fn cancel_all_jobs(&self) {
        for entry in self.jobs.iter() {
            entry.value().cancel();
        }
    }

    // ----- live authorization grants -----

    pub fn insert_live_grant(&self, grant: Arc<LiveGrant>) {
        self.live_grants.insert(grant.handle_id.clone(), grant);
    }

    pub fn live_grant(&self, handle_id: &str) -> Option<Arc<LiveGrant>> {
        self.live_grants
            .get(handle_id)
            .map(|entry| Arc::clone(entry.value()))
    }

    pub fn remove_live_grant(&self, handle_id: &str) -> Option<Arc<LiveGrant>> {
        self.live_grants.remove(handle_id).map(|(_, grant)| grant)
    }

    pub fn list_live_grants(&self) -> Vec<serde_json::Value> {
        let mut list: Vec<serde_json::Value> = self
            .live_grants
            .iter()
            .map(|entry| entry.value().describe())
            .collect();
        list.sort_by(|a, b| a["handle_id"].as_str().cmp(&b["handle_id"].as_str()));
        list
    }

    /// Invalidate grants bound to a connection or a specific generation.
    /// The matched grants wake waiters synchronously; UI release is spawned
    /// on the current runtime when one exists.
    pub fn revoke_live_for_connection(
        &self,
        connection_id: &str,
        generation: Option<u64>,
    ) -> Vec<String> {
        let mut revoked = Vec::new();
        for entry in self.live_grants.iter() {
            let grant = entry.value();
            if grant.connection_id == connection_id
                && generation.is_none_or(|generation| generation != grant.generation)
            {
                let first = grant.mark_invalidated("target connection or generation changed");
                revoked.push(grant.handle_id.clone());
                if first {
                    let grant = Arc::clone(grant);
                    if let Ok(handle) = tokio::runtime::Handle::try_current() {
                        handle.spawn(async move {
                            let _ = grant.release_own_ui().await;
                        });
                    }
                }
            }
        }
        revoked
    }

    /// Revoke and release every live grant in this session.
    pub async fn revoke_all_live(&self, reason: &str) -> Vec<String> {
        let grants: Vec<Arc<LiveGrant>> = self
            .live_grants
            .iter()
            .map(|entry| Arc::clone(entry.value()))
            .collect();
        let mut revoked = Vec::new();
        for grant in grants {
            grant.mark_revoked(reason);
            let _ = grant.release_own_ui().await;
            revoked.push(grant.handle_id.clone());
        }
        revoked
    }

    // ----- capture recording sessions -----

    pub fn insert_recording(&self, recording: Arc<RecordingSession>) {
        self.recordings.insert(recording.id.clone(), recording);
    }

    pub fn recording(&self, session_id: &str) -> Option<Arc<RecordingSession>> {
        self.recordings
            .get(session_id)
            .map(|entry| Arc::clone(entry.value()))
    }

    pub fn remove_recording(&self, session_id: &str) -> Option<Arc<RecordingSession>> {
        self.recordings
            .remove(session_id)
            .map(|(_, recording)| recording)
    }

    pub fn recordings_for_connection(&self, connection_id: &str) -> Vec<Arc<RecordingSession>> {
        self.recordings
            .iter()
            .filter(|entry| entry.value().connection.connection_id == connection_id)
            .map(|entry| Arc::clone(entry.value()))
            .collect()
    }

    pub fn list_recordings(&self) -> Vec<serde_json::Value> {
        let mut list: Vec<serde_json::Value> = self
            .recordings
            .iter()
            .map(|entry| {
                let recording = entry.value();
                serde_json::json!({
                    "session_id": recording.id,
                    "handle_id": recording.handle_id,
                    "connection_id": recording.connection.connection_id,
                    "generation": recording.connection.generation,
                    "target": recording.target,
                    "scopes": recording.scope_names(),
                    "expires_at": recording.expires_at,
                })
            })
            .collect();
        list.sort_by(|a, b| a["session_id"].as_str().cmp(&b["session_id"].as_str()));
        list
    }

    /// Invalidate recordings bound to a connection. `keep_generation` is the
    /// newly installed generation, or `None` to invalidate every recording for
    /// the connection when it is removed.
    pub fn invalidate_recordings_for_connection(
        &self,
        connection_id: &str,
        keep_generation: Option<u64>,
    ) -> Vec<String> {
        let mut invalidated = Vec::new();
        for entry in self.recordings.iter() {
            let recording = entry.value();
            if recording.connection.connection_id != connection_id {
                continue;
            }
            if keep_generation
                .is_some_and(|generation| generation == recording.connection.generation)
            {
                continue;
            }
            invalidated.push(recording.id.clone());
            invalidate_recording(
                recording,
                "target connection or generation changed",
                "authorization_invalidated",
            );
        }
        invalidated
    }

    /// Invalidate and finalize every recording during explicit shutdown.
    pub async fn revoke_all_recordings(&self, reason: &str) -> Vec<String> {
        let recordings: Vec<Arc<RecordingSession>> = self
            .recordings
            .iter()
            .map(|entry| Arc::clone(entry.value()))
            .collect();
        let mut invalidated = Vec::new();
        for recording in recordings {
            invalidated.push(recording.id.clone());
            recording.mark_invalidated(reason, "authorization_revoked");
            super::recording::finalize_invalidated(&recording).await;
        }
        invalidated
    }

    // ----- expiry -----

    /// Release records that have been idle for too long. Running it twice in
    /// a row releases nothing the second time.
    pub async fn reap_idle(&self) -> ReapReport {
        self.reap_at(self.elapsed_ms()).await
    }

    /// Release records that are idle at session clock value `now`.
    pub async fn reap_at(&self, now: u64) -> ReapReport {
        let idle_ms = IDLE_EXPIRY.as_millis() as u64;
        let trace_retention_ms = TRACE_RETENTION.as_millis() as u64;
        let closed_retention_ms = CLOSED_RETENTION.as_millis() as u64;
        let mut report = ReapReport::default();
        self.orphan_grants
            .retain(|_, state| state.expires_at_ms >= now);

        let mut finished_traces = Vec::new();
        for mut entry in self.traces.iter_mut() {
            if entry.state == TraceState::Active
                && now > entry.started_ms + entry.duration_ms + TRACE_GRACE.as_millis() as u64
            {
                entry.state = TraceState::Expired;
                entry.stopped_ms = Some(now);
                report.expired_traces.push(entry.id.clone());
            } else if entry.state != TraceState::Active {
                let deadline = entry
                    .stopped_ms
                    .unwrap_or(entry.started_ms + entry.duration_ms)
                    .saturating_add(trace_retention_ms);
                if now > deadline {
                    finished_traces.push(entry.key().clone());
                }
            }
        }
        for id in finished_traces {
            if self.traces.remove(&id).is_some() {
                report.removed_traces.push(id);
            }
        }

        let stale_snapshots: Vec<String> = self
            .snapshots
            .iter()
            .filter(|entry| now.saturating_sub(entry.value().last_used_ms()) > idle_ms)
            .map(|entry| entry.key().clone())
            .collect();
        for id in stale_snapshots {
            if self.delete_snapshot(&id) {
                report.removed_snapshots.push(id);
            }
        }

        let stale_sandboxes: Vec<Arc<SandboxHandle>> = self
            .sandboxes
            .iter()
            .filter(|entry| {
                let handle = entry.value();
                let ttl_ms = handle.spec.ttl_ms();
                now.saturating_sub(handle.last_used_ms.load(Ordering::SeqCst)) > ttl_ms
            })
            .map(|entry| Arc::clone(entry.value()))
            .collect();
        for handle in stale_sandboxes {
            // Never block the reaper behind an in-progress tool call. A
            // running operation is left alone until it releases the lock;
            // a blocked UI wait is woken by destroy/close, not by a second
            // lock acquisition here.
            let had_sandbox = match handle.inner.try_lock() {
                Ok(inner) => {
                    // Acquiring the operation lock proves no tool call is in
                    // progress. A leftover `Running` status from a cancelled
                    // request is therefore reclaimable; an active call is
                    // protected by the TryLock failure branch above.
                    if matches!(
                        inner.status,
                        SandboxStatus::Starting | SandboxStatus::Closing
                    ) {
                        false
                    } else {
                        inner.sandbox.is_some()
                    }
                }
                Err(_) => false,
            };
            if had_sandbox {
                let cleanup = self.close_sandbox_at(&handle, now).await;
                let mut inner = handle.inner.lock().await;
                if cleanup.as_ref().is_some_and(CleanupReport::ok) {
                    inner.status = SandboxStatus::Expired;
                }
                drop(inner);
                report.destroyed_sandboxes.push(handle.id.clone());
            }
        }

        // Closed or failed records have a final deletion deadline, so a
        // long-lived session does not keep them forever.
        let expired_sandboxes: Vec<String> = self
            .sandboxes
            .iter()
            .filter_map(|entry| {
                let handle = entry.value();
                let inner = handle.inner.try_lock().ok()?;
                if inner.sandbox.is_some() {
                    return None;
                }
                let closed = inner.closed_ms?;
                (now > closed.saturating_add(closed_retention_ms)).then(|| entry.key().clone())
            })
            .collect();
        for id in expired_sandboxes {
            if self.sandboxes.remove(&id).is_some() {
                report.removed_sandboxes.push(id);
            }
        }

        let _ = self
            .artifacts
            .remove_expired(Duration::from_millis(idle_ms));
        let stale_jobs: Vec<String> = self
            .jobs
            .iter()
            .filter(|entry| {
                entry.value().is_finished()
                    && now.saturating_sub(entry.value().last_used_ms()) > idle_ms
            })
            .map(|entry| entry.key().clone())
            .collect();
        for id in stale_jobs {
            self.remove_job(&id);
            if let Some(handle) = self.take_job_handle(&id) {
                handle.abort();
            }
            report.removed_jobs.push(id);
        }

        report
    }

    /// Destroy a sandbox once and record its terminal status. Cancellation
    /// while waiting keeps the sandbox handle in place for a retry or drop.
    pub async fn close_sandbox_at(
        &self,
        handle: &SandboxHandle,
        now_ms: u64,
    ) -> Option<CleanupReport> {
        // Wake blocked waits/reads outside the operation lock so a run holding
        // the lock can observe cancellation and release it promptly.
        handle.ui.cancel_waits();
        let mut inner = handle.inner.lock().await;
        if inner.closed_ms.is_none() {
            inner.closed_ms = Some(now_ms);
        }
        if inner.sandbox.is_none() {
            return inner.cleanup.clone();
        }
        inner.status = SandboxStatus::Closing;
        let cleanup = match inner.sandbox.as_mut() {
            Some(sandbox) => sandbox.destroy().await,
            None => CleanupReport::default(),
        };
        inner.sandbox = None;
        inner.status = if cleanup.ok() {
            SandboxStatus::Closed
        } else {
            SandboxStatus::CleanupFailed
        };
        inner.cleanup = Some(cleanup.clone());
        let removed_images = self.artifacts.remove_owner(&handle.id);
        if removed_images > 0 {
            // Artifacts are private to the session; only the count is noted.
            let _ = removed_images;
        }
        let _ = self;
        Some(cleanup)
    }

    /// Release everything. Used when a session is torn down explicitly.
    pub async fn shutdown(&self) -> ReapReport {
        let mut report = ReapReport::default();

        self.cancel_all_jobs();
        report.revoked_live = self.revoke_all_live("mcp session shutdown").await;
        report.invalidated_recordings = self.revoke_all_recordings("mcp session shutdown").await;
        for entry in self.traces.iter() {
            report.expired_traces.push(entry.key().clone());
        }
        self.traces.clear();

        let snapshot_ids: Vec<String> = self.snapshots.iter().map(|e| e.key().clone()).collect();
        for id in snapshot_ids {
            if self.delete_snapshot(&id) {
                report.removed_snapshots.push(id);
            }
        }

        self.artifacts.clear();
        self.orphan_grants.clear();

        let now = self.elapsed_ms();
        let sandboxes: Vec<Arc<SandboxHandle>> = self
            .sandboxes
            .iter()
            .map(|entry| Arc::clone(entry.value()))
            .collect();
        for handle in sandboxes {
            if let Some(cleanup) = self.close_sandbox_at(&handle, now).await
                && cleanup.ok()
            {
                report.destroyed_sandboxes.push(handle.id.clone());
            }
        }

        let job_ids: Vec<String> = self.jobs.iter().map(|e| e.key().clone()).collect();
        for id in job_ids {
            if let Some(job) = self.jobs.get(&id) {
                job.value().cancel();
            }
            if let Some(handle) = self.take_job_handle(&id) {
                handle.abort();
                let _ = handle.await;
            }
            if self.remove_job(&id) {
                report.removed_jobs.push(id);
            }
        }

        report
    }
}

impl SandboxHandle {
    pub fn new(
        id: String,
        spec: SandboxSpec,
        sandbox: Sandbox,
        created_at: String,
        now_ms: u64,
        confirmed_digest: Option<String>,
    ) -> Arc<Self> {
        let ui = Arc::clone(&sandbox.ui);
        let terminal = sandbox.terminal.clone();
        Arc::new(Self {
            id,
            spec,
            created_at,
            last_used_ms: AtomicU64::new(now_ms),
            confirmed_digest,
            ui,
            terminal,
            inner: AsyncMutex::new(SandboxInner {
                sandbox: Some(sandbox),
                status: SandboxStatus::Ready,
                cleanup: None,
                last_error: None,
                closed_ms: None,
            }),
        })
    }

    pub fn touch(&self, now_ms: u64) {
        self.last_used_ms.store(now_ms, Ordering::SeqCst);
    }

    pub fn describe(&self) -> serde_json::Value {
        serde_json::json!({
            "experiment_id": self.id,
            "mode": self.spec.mode,
            "label": self.spec.label,
            "created_at": self.created_at,
            "ttl_ms": self.spec.ttl_ms(),
            "network_allowed": self.spec.allow_network(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::server::debug::snapshot::{Section, Snapshot};

    fn snapshot(id: &str, bytes: usize, last_used_ms: u64) -> Arc<Snapshot> {
        Arc::new(Snapshot {
            id: id.to_string(),
            label: None,
            connection: ConnectionRef {
                connection_id: "conn".to_string(),
                generation: 1,
            },
            target: None,
            collection_started_at: "2026-12-14T00:00:00Z".to_string(),
            collected_at: "2026-12-14T00:00:01Z".to_string(),
            sections: std::collections::BTreeMap::from([(
                "options".to_string(),
                Section::default(),
            )]),
            bytes,
            last_used: AtomicU64::new(last_used_ms),
        })
    }

    #[test]
    fn test_new_session_has_private_empty_tables() {
        let a = DebugSession::new();
        let b = DebugSession::new();
        assert_ne!(a.id(), b.id());
        assert!(a.list_snapshots().is_empty());
        assert!(b.list_traces().is_empty());
        assert_eq!(a.next_id("trace"), "trace-0001");
        assert_eq!(a.next_id("trace"), "trace-0002");
        assert_eq!(b.next_id("trace"), "trace-0001");
    }

    #[test]
    fn test_snapshot_budget_is_enforced_and_released() {
        let session = DebugSession::new();
        session
            .insert_snapshot(snapshot("s1", SESSION_BUDGET_BYTES - 10, 0))
            .unwrap();
        assert_eq!(session.snapshot_bytes(), SESSION_BUDGET_BYTES - 10);
        // The next snapshot does not fit and must not be stored.
        assert!(session.insert_snapshot(snapshot("s2", 11, 0)).is_err());
        assert!(session.snapshot("s2").is_none());
        assert_eq!(session.snapshot_bytes(), SESSION_BUDGET_BYTES - 10);
        assert!(session.delete_snapshot("s1"));
        assert!(!session.delete_snapshot("s1"));
        assert_eq!(session.snapshot_bytes(), 0);
        session
            .insert_snapshot(snapshot("s3", SESSION_BUDGET_BYTES, 0))
            .unwrap();
    }

    #[test]
    fn test_detach_traces_only_touches_active_traces_of_the_connection() {
        let session = DebugSession::new();
        let make = |id: &str, connection: &str, state| TraceHandle {
            id: id.to_string(),
            connection: ConnectionRef {
                connection_id: connection.to_string(),
                generation: 1,
            },
            target: None,
            started_at: "now".to_string(),
            duration_ms: 1000,
            retention_ms: 60000,
            capacity: 10,
            events: vec!["BufWritePre".to_string()],
            state,
            started_ms: 0,
            stopped_ms: None,
        };
        session.insert_trace(make("t1", "a", TraceState::Active));
        session.insert_trace(make("t2", "a", TraceState::Stopped));
        session.insert_trace(make("t3", "b", TraceState::Active));

        let mut detached = session.detach_traces("a");
        detached.sort();
        assert_eq!(detached, vec!["t1".to_string(), "t2".to_string()]);
        assert_eq!(session.trace("t1").unwrap().state, TraceState::Detached);
        assert_eq!(session.trace("t2").unwrap().state, TraceState::Detached);
        assert_eq!(session.trace("t3").unwrap().state, TraceState::Active);
        assert!(session.detach_traces("a").is_empty());
    }

    #[tokio::test]
    async fn test_reap_idle_is_idempotent() {
        let session = DebugSession::new();
        let idle_ms = IDLE_EXPIRY.as_millis() as u64;
        session.insert_snapshot(snapshot("old", 10, 0)).unwrap();
        session
            .insert_snapshot(snapshot("new", 10, idle_ms))
            .unwrap();

        let first = session.reap_at(idle_ms + 1).await;
        assert_eq!(first.removed_snapshots, vec!["old".to_string()]);
        let second = session.reap_at(idle_ms + 1).await;
        assert!(second.is_empty());
        assert!(session.snapshot("new").is_some());
        assert_eq!(session.snapshot_bytes(), 10);

        let shutdown = session.shutdown().await;
        assert_eq!(shutdown.removed_snapshots, vec!["new".to_string()]);
        assert_eq!(session.snapshot_bytes(), 0);
    }

    #[tokio::test]
    async fn test_trace_expiry_marks_instead_of_removing() {
        let session = DebugSession::new();
        session.insert_trace(TraceHandle {
            id: "t".to_string(),
            connection: ConnectionRef {
                connection_id: "a".to_string(),
                generation: 1,
            },
            target: None,
            started_at: "now".to_string(),
            duration_ms: 1_000,
            retention_ms: 60_000,
            capacity: 10,
            events: vec![],
            state: TraceState::Active,
            started_ms: 0,
            stopped_ms: None,
        });
        // Still inside its duration plus the grace period.
        assert!(session.reap_at(30_000).await.expired_traces.is_empty());
        let report = session.reap_at(60_000).await;
        assert_eq!(report.expired_traces, vec!["t".to_string()]);
        assert_eq!(session.trace("t").unwrap().state, TraceState::Expired);
        // A second pass has nothing left to expire.
        assert!(session.reap_at(60_000).await.expired_traces.is_empty());
    }
    #[tokio::test]
    async fn test_reap_removes_closed_sandboxes_and_expired_traces_after_final_deadline() {
        let session = DebugSession::new();
        session.insert_trace(TraceHandle {
            id: "stopped".to_string(),
            connection: ConnectionRef {
                connection_id: "a".to_string(),
                generation: 1,
            },
            target: None,
            started_at: "now".to_string(),
            duration_ms: 1_000,
            retention_ms: TRACE_RETENTION.as_millis() as u64,
            capacity: 10,
            events: vec![],
            state: TraceState::Stopped,
            started_ms: 0,
            stopped_ms: Some(0),
        });
        session.insert_sandbox(Arc::new(SandboxHandle {
            id: "closed".to_string(),
            spec: SandboxSpec::default(),
            created_at: "now".to_string(),
            last_used_ms: AtomicU64::new(0),
            confirmed_digest: None,
            ui: UiRuntime::new("test-session", "closed", 80, 24),
            terminal: None,
            inner: AsyncMutex::new(SandboxInner {
                sandbox: None,
                status: SandboxStatus::Closed,
                cleanup: Some(CleanupReport {
                    process_reaped: true,
                    directory_removed: true,
                    notes: vec![],
                    ..Default::default()
                }),
                last_error: None,
                closed_ms: Some(0),
            }),
        }));

        let before = session.reap_at(1_000).await;
        assert!(before.removed_traces.is_empty());
        assert!(before.removed_sandboxes.is_empty());

        let after = session
            .reap_at(TRACE_RETENTION.as_millis() as u64 + CLOSED_RETENTION.as_millis() as u64 + 1)
            .await;
        assert_eq!(after.removed_traces, vec!["stopped".to_string()]);
        assert_eq!(after.removed_sandboxes, vec!["closed".to_string()]);
        assert!(session.trace("stopped").is_none());
        assert!(session.sandbox("closed").is_none());
    }

    #[test]
    fn orphan_grants_are_session_bound_single_use_and_expiring() {
        let session = DebugSession::new();
        let other = DebugSession::new();
        let identity = DirectoryIdentity { dev: 1, ino: 42 };
        let (digest, ttl_ms) = session.issue_orphan_grant(
            "abc123".to_string(),
            "nvim-mcp-dbg-abc123".to_string(),
            identity,
            "record-digest".to_string(),
        );
        assert_eq!(ttl_ms, ORPHAN_GRANT_TTL_MS);
        assert_eq!(digest.len(), 64);

        let now = session.now_ms();
        // A wrong digest does not consume the grant.
        let error = session
            .take_orphan_grant("abc123", "wrong-digest", now)
            .unwrap_err();
        assert_eq!(error.0, "digest_mismatch");

        // Another session's secret/table cannot accept the digest.
        let error = other.take_orphan_grant("abc123", &digest, now).unwrap_err();
        assert_eq!(error.0, "unknown_candidate");

        // Re-listing overwrites the candidate grant; old digest stops working.
        let (new_digest, _) = session.issue_orphan_grant(
            "abc123".to_string(),
            "nvim-mcp-dbg-abc123".to_string(),
            identity,
            "new-record-digest".to_string(),
        );
        assert_ne!(new_digest, digest);
        let error = session
            .take_orphan_grant("abc123", &digest, now)
            .unwrap_err();
        assert_eq!(error.0, "digest_mismatch");

        // Consuming the current digest succeeds exactly once.
        let grant = session
            .take_orphan_grant("abc123", &new_digest, now)
            .unwrap();
        assert_eq!(grant.directory_name, "nvim-mcp-dbg-abc123");
        assert_eq!(grant.record_digest, "new-record-digest");
        let error = session
            .take_orphan_grant("abc123", &new_digest, now)
            .unwrap_err();
        assert_eq!(error.0, "unknown_candidate");

        // Expired grants are rejected and removed.
        let (expiring, _) = session.issue_orphan_grant(
            "def456".to_string(),
            "nvim-mcp-dbg-def456".to_string(),
            identity,
            "record".to_string(),
        );
        let after_expiry = session.now_ms() + ORPHAN_GRANT_TTL_MS + 1;
        let error = session
            .take_orphan_grant("def456", &expiring, after_expiry)
            .unwrap_err();
        assert_eq!(error.0, "digest_expired");
        let error = session
            .take_orphan_grant("def456", &expiring, after_expiry)
            .unwrap_err();
        assert_eq!(error.0, "unknown_candidate");
    }
}
