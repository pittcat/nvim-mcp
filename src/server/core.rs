use std::path::Path;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use dashmap::DashMap;
use rmcp::{ErrorData as McpError, RoleServer, service::RequestContext};
use tracing::{debug, info, warn};

use crate::{
    logging::{preview_text, request_context_id},
    neovim::{
        DiscoveryOptions, IdentityScope, InstanceIdentity, NeovimClientTrait, NeovimError,
        discover_instances,
        monitor::{Backoff, pick_recovery_target},
    },
    server::{
        debug::session::DebugSession,
        diagnosis::DiagnosisCache,
        execution::ExecutionRegistry,
        reduction::ReductionRegistry,
        hybrid_router::{DynamicToolBox, HybridToolRouter},
        lua_tools,
        subscriptions::SubscriptionManager,
    },
};

/// A Neovim client handle that can be cloned and held across await points
/// without borrowing the connection table.
pub type SharedNeovimClient = Arc<dyn NeovimClientTrait + Send + Sync>;

/// Liveness of a connection record as last observed by a bounded probe.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ConnectionState {
    /// The last probe answered, or the connection has not been probed yet.
    Active,
    /// The last probe timed out; the connection may still recover.
    Unresponsive,
}

/// One connection record: the client, its target, its identity and its
/// generation are replaced together, so readers never see a mismatched pair.
#[derive(Clone)]
pub struct ConnectionRecord {
    pub client: SharedNeovimClient,
    pub target: Option<String>,
    pub generation: u64,
    pub identity: Option<InstanceIdentity>,
    pub state: ConnectionState,
    pub last_probe_ms: Option<u64>,
}

/// A coherent, cloned view of one connection taken under a single lock pass.
#[derive(Clone)]
pub struct ConnectionSnapshot {
    pub connection_id: String,
    pub client: SharedNeovimClient,
    pub target: Option<String>,
    pub generation: u64,
    pub identity: Option<InstanceIdentity>,
    pub state: ConnectionState,
    pub last_probe_ms: Option<u64>,
}

/// A connection pinned for one tool call: the client and the generation come
/// from the same record, so a concurrent reconnect can be detected by
/// re-checking the generation before the call is sent.
#[derive(Clone)]
pub struct PinnedConnection {
    pub connection_id: String,
    pub client: SharedNeovimClient,
    pub generation: u64,
}

/// The result of a liveness probe for one connection, ready for listing.
#[derive(Clone, serde::Serialize)]
pub struct ConnectionStatus {
    pub connection_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    pub generation: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub identity: Option<InstanceIdentity>,
    pub state: ConnectionState,
    /// Unix milliseconds of the last completed liveness probe.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_probe_ms: Option<u64>,
}

/// Optional identity the caller expects a target to have at bind time.
#[derive(Debug, Default, serde::Deserialize, schemars::JsonSchema)]
pub struct ExpectedIdentity {
    /// Expected process ID reported by the instance
    #[serde(default)]
    pub pid: Option<u64>,
    /// Expected `v:servername`
    #[serde(default)]
    pub servername: Option<String>,
}

impl ExpectedIdentity {
    pub fn is_empty(&self) -> bool {
        self.pid.is_none() && self.servername.is_none()
    }

    fn matches(&self, identity: &InstanceIdentity) -> bool {
        self.pid.is_none_or(|pid| identity.pid == Some(pid))
            && self
                .servername
                .as_deref()
                .is_none_or(|name| identity.servername.as_deref() == Some(name))
    }
}

/// The identity scope implied by a target string.
pub fn identity_scope_for(target: &str) -> IdentityScope {
    match classify_target(target) {
        TargetKind::Tcp => IdentityScope::Remote,
        TargetKind::Path => IdentityScope::Local,
    }
}

/// A target captured from the startup connection set for a fresh HTTP session.
///
/// The session reconnects it on first use and verifies the captured identity,
/// so a different process that has since reused the address is never inherited.
#[derive(Clone, Debug)]
pub struct StartupTarget {
    pub target: String,
    pub identity: Option<InstanceIdentity>,
}

/// Per-session startup reconnection state.
struct SessionStartup {
    targets: Vec<StartupTarget>,
    /// Serializes the first-access reconnection so simultaneous requests do not
    /// open duplicate channels.
    gate: tokio::sync::Mutex<()>,
    /// Whether the one-time startup attempt has run.
    attempted: AtomicBool,
}

/// Whether a freshly probed identity still matches the captured startup target.
fn startup_identity_matches(expected: &InstanceIdentity, actual: &InstanceIdentity) -> bool {
    expected.is_same_instance(actual)
        && match (expected.cwd.as_deref(), actual.cwd.as_deref()) {
            (Some(a), Some(b)) => same_path_root(a, b),
            _ => true,
        }
}

/// Minimum pause between auto-mode liveness rounds.
const AUTO_REFRESH_INTERVAL_MS: u64 = 5_000;
/// Base delay of the bounded auto-recovery backoff.
const AUTO_RECOVERY_BASE: Duration = Duration::from_secs(5);
/// Cap of the bounded auto-recovery backoff.
const AUTO_RECOVERY_CAP: Duration = Duration::from_secs(60);
/// Auto mode gives up on a dead binding after this many failed recoveries.
const AUTO_RECOVERY_MAX_ATTEMPTS: u32 = 5;
/// How long a removed dead connection ID is remembered as stale, so a later
/// query can still distinguish it from an ID that was never connected.
pub const STALE_CONNECTION_TTL_MS: u64 = 5 * 60 * 1000;
/// Upper bound on remembered stale connection IDs per registry/session.
pub const MAX_STALE_CONNECTIONS: usize = 64;

/// Short-lived record of a connection ID whose dead binding was removed.
/// Scoped to one server registry (one HTTP session), never process-global.
#[derive(Debug, Clone)]
struct StaleConnection {
    target: Option<String>,
    generation: u64,
    identity: Option<InstanceIdentity>,
    stale_at_ms: u64,
}

/// Auto-mode recovery bookkeeping for one connection ID.
#[derive(Debug, Clone, Copy)]
struct RecoveryAttempt {
    attempt: u32,
    next_attempt_ms: u64,
}

/// Per-session auto-mode refresh state. A single gate serializes rounds, so
/// overlapping requests never probe or recover the same binding twice.
struct AutoRecovery {
    gate: tokio::sync::Mutex<()>,
    last_round_ms: AtomicU64,
    attempts: DashMap<String, RecoveryAttempt>,
}

/// How a connection target string should be dialed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TargetKind {
    /// A local Unix socket path (or Windows named pipe).
    Path,
    /// A TCP address such as `127.0.0.1:6666` or `[::1]:6666`.
    Tcp,
}

/// Classify a target string as a TCP address or a local path.
///
/// Bracketed IPv6 addresses (`[::1]:6666`) and bare IPv4 with a port parse as
/// `SocketAddr`; anything else is treated as a local path.
pub fn classify_target(target: &str) -> TargetKind {
    if target.parse::<std::net::SocketAddr>().is_ok() {
        TargetKind::Tcp
    } else {
        TargetKind::Path
    }
}

/// Dial `target` using whichever transport its string implies.
pub async fn connect_target(target: &str) -> Result<SharedNeovimClient, NeovimError> {
    match classify_target(target) {
        TargetKind::Tcp => {
            let mut client = crate::neovim::NeovimClient::<tokio::net::TcpStream>::default();
            client.connect_tcp(target).await?;
            Ok(Arc::new(client))
        }
        TargetKind::Path => {
            let mut client = crate::neovim::NeovimClient::default();
            client.connect_path(target).await?;
            Ok(Arc::new(client))
        }
    }
}

impl From<NeovimError> for McpError {
    fn from(err: NeovimError) -> Self {
        let kind = err.kind();
        let data = Some(serde_json::json!({ "error_type": kind }));
        // The message keeps the error kind as a prefix ("Timeout: ...",
        // "Conversion error: ..."), while the payload carries it as a field.
        let message = err.to_string();
        match err {
            NeovimError::Connection(_) => McpError::invalid_request(message, data),
            NeovimError::Api(_) | NeovimError::Timeout(_) | NeovimError::Conversion(_) => {
                McpError::internal_error(message, data)
            }
        }
    }
}

/// Public view of a cleared stale connection record.
#[derive(Debug, Clone)]
pub struct StaleConnectionInfo {
    pub target: Option<String>,
    pub generation: u64,
}

#[derive(Clone)]
pub struct NeovimMcpServer {
    pub nvim_clients: Arc<DashMap<String, ConnectionRecord>>,
    pub hybrid_router: HybridToolRouter,
    pub connect_mode: Option<String>,
    /// Debug records (traces, snapshots, sandboxes) private to this service
    /// session. Clones of the server share them; HTTP sessions get their own.
    pub debug_session: Arc<DebugSession>,
    /// Diagnosis snapshots private to this service session.
    pub diagnosis: Arc<DiagnosisCache>,
    /// Minimal reproduction reduction plans and jobs private to this session.
    pub reduction: Arc<ReductionRegistry>,
    /// Optional tool group filter (`--tool-group diagnostics`).
    pub tool_groups: Vec<String>,
    /// Monitored execution records private to this service session.
    pub execution: Arc<ExecutionRegistry>,
    /// Per-target async locks serializing install/replacement, so a stale
    /// connect attempt can never overwrite a newer generation.
    connect_locks: Arc<DashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    /// Startup targets a fresh HTTP session must reconnect on first use. The
    /// template carries descriptors only, never another session's live handles.
    startup: Option<Arc<SessionStartup>>,
    /// Auto-mode refresh and bounded recovery state for this session.
    auto_recovery: Arc<AutoRecovery>,
    /// Recently removed dead connection IDs, scoped to this registry.
    stale_connections: Arc<DashMap<String, StaleConnection>>,
    /// Per-session MCP resource subscriptions and their target event tasks.
    pub(crate) subscriptions: SubscriptionManager,
    /// Fixed local authorization ceiling for automatic prompt dismissal. Set
    /// by the user before the server starts; tool requests cannot widen it.
    prompt_recovery_grant: bool,
}

impl NeovimMcpServer {
    pub fn new() -> Self {
        Self::with_connect_mode(None)
    }

    pub fn with_connect_mode(connect_mode: Option<String>) -> Self {
        debug!("Creating new NeovimMcpServer instance");
        let static_router = crate::server::tools::build_tool_router();
        let static_tool_descriptions = Self::tool_descriptions();
        let debug_session = DebugSession::new();
        Self {
            nvim_clients: Arc::new(DashMap::new()),
            hybrid_router: HybridToolRouter::new(static_router, static_tool_descriptions),
            connect_mode,
            debug_session,
            diagnosis: Arc::new(DiagnosisCache::new()),
            reduction: Arc::new(ReductionRegistry::new()),
            tool_groups: Vec::new(),
            execution: Arc::new(ExecutionRegistry::new()),
            connect_locks: Arc::new(DashMap::new()),
            startup: None,
            auto_recovery: Arc::new(AutoRecovery {
                gate: tokio::sync::Mutex::new(()),
                last_round_ms: AtomicU64::new(0),
                attempts: DashMap::new(),
            }),
            stale_connections: Arc::new(DashMap::new()),
            subscriptions: SubscriptionManager::new(),
            prompt_recovery_grant: false,
        }
    }

    /// Fix the local prompt recovery authorization ceiling for this server.
    /// This is a local configuration choice made before serving; per-request
    /// parameters can only narrow it.
    pub fn with_prompt_recovery(mut self, enabled: bool) -> Self {
        self.prompt_recovery_grant = enabled;
        self
    }

    /// Restrict the advertised and callable tool surface to named groups.
    pub fn with_tool_groups(mut self, groups: Vec<String>) -> Self {
        self.tool_groups = groups;
        self
    }

    /// Whether a tool is visible and callable under the configured groups.
    pub fn tool_group_allows(&self, name: &str) -> bool {
        if self.tool_groups.is_empty() {
            return true;
        }
        let diagnostics = self.tool_groups.iter().any(|group| group == "diagnostics");
        if !diagnostics {
            return true;
        }
        matches!(
            name,
            "get_targets"
                | "list_instances"
                | "inspect_instance"
                | "resolve_instance"
                | "connection_status"
                | "connect"
                | "connect_tcp"
                | "disconnect"
                | "reconnect"
                | "diagnose"
                | "debug_get_environment"
                | "debug_get_messages"
                | "debug_inspect_keymap"
                | "debug_inspect_option"
                | "debug_inspect_command"
                | "debug_inspect_plugin"
                | "debug_inspect_autocmd"
                | "debug_inspect_lsp"
                | "debug_inspect_runtime"
        )
    }

    pub fn prompt_recovery_granted(&self) -> bool {
        self.prompt_recovery_grant
    }

    /// Remove expired stale records. Newest entries survive capacity eviction.
    fn prune_stale_connections_at(&self, now_ms: u64) {
        let expired: Vec<String> = self
            .stale_connections
            .iter()
            .filter(|entry| {
                now_ms.saturating_sub(entry.value().stale_at_ms) >= STALE_CONNECTION_TTL_MS
            })
            .map(|entry| entry.key().clone())
            .collect();
        for connection_id in expired {
            self.stale_connections.remove(&connection_id);
        }
    }

    /// Remember a removed dead connection ID with a short TTL and bounded
    /// capacity. The generation is kept so a new binding for the same ID
    /// starts above it and old callbacks cannot match the new record.
    fn record_stale_connection_at(
        &self,
        connection_id: &str,
        record: &ConnectionRecord,
        now_ms: u64,
    ) {
        self.prune_stale_connections_at(now_ms);
        if !self.stale_connections.contains_key(connection_id)
            && self.stale_connections.len() >= MAX_STALE_CONNECTIONS
            && let Some(oldest) = self
                .stale_connections
                .iter()
                .min_by_key(|entry| entry.value().stale_at_ms)
                .map(|entry| entry.key().clone())
        {
            self.stale_connections.remove(&oldest);
        }
        let target = record.target.clone().or_else(|| record.client.target());
        self.stale_connections.insert(
            connection_id.to_string(),
            StaleConnection {
                target,
                generation: record.generation,
                identity: record.identity.clone(),
                stale_at_ms: now_ms,
            },
        );
    }

    fn record_stale_connection(&self, connection_id: &str, record: &ConnectionRecord) {
        self.record_stale_connection_at(connection_id, record, now_millis());
    }

    fn stale_connection_snapshot(
        &self,
        connection_id: &str,
        now_ms: u64,
    ) -> Option<StaleConnection> {
        self.prune_stale_connections_at(now_ms);
        self.stale_connections
            .get(connection_id)
            .map(|entry| entry.value().clone())
    }

    fn stale_connection_error(
        &self,
        connection_id: &str,
        target: Option<String>,
        generation: u64,
        identity: Option<InstanceIdentity>,
        stale_at_ms: u64,
    ) -> McpError {
        let shown_target = target
            .as_deref()
            .map(|target| preview_text(target, 80))
            .unwrap_or_else(|| "Unknown".to_string());
        McpError::invalid_request(
            format!(
                "Neovim connection for ID '{}' is no longer active (target: {}). Please reconnect using the reconnect tool or connect again.",
                connection_id, shown_target
            ),
            Some(serde_json::json!({
                "connection_id": connection_id,
                "target": shown_target,
                "generation": generation,
                "identity": identity,
                "stale": true,
                "stale_since_ms": stale_at_ms,
                "error_type": "stale_connection",
                "suggested_action": "reconnect",
                "auto_retry": false,
                "recovery_note": "Reconnect re-binds the verified identity; do not automatically replay execution requests."
            })),
        )
    }

    fn unknown_connection_error(&self, connection_id: &str) -> McpError {
        McpError::invalid_request(
            format!("No Neovim connection found for ID: {connection_id}"),
            Some(serde_json::json!({
                "connection_id": connection_id,
                "error_type": "unknown_connection"
            })),
        )
    }

    /// Current generation of a connection ID, or `None` when the ID is unknown.
    pub fn connection_generation(&self, connection_id: &str) -> Option<u64> {
        self.nvim_clients
            .get(connection_id)
            .map(|entry| entry.value().generation)
    }

    /// Install a client under `connection_id` and start a new generation.
    /// The client, target and generation are replaced as one record.
    pub fn install_client(&self, connection_id: &str, client: SharedNeovimClient) -> u64 {
        self.install_client_with_identity(connection_id, client, None)
    }

    /// Acquire the async lock that serializes install/replacement for `target`.
    ///
    /// Returns the cloned lock handle; the caller holds the returned guard
    /// across the connect-verify-commit sequence so a stale connect attempt
    /// can never overwrite a newer generation.
    pub(crate) fn connect_lock(&self, target: &str) -> Arc<tokio::sync::Mutex<()>> {
        self.connect_locks
            .entry(target.to_string())
            .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
            .clone()
    }

    /// Install a client under `connection_id`, recording its verified identity.
    ///
    /// The client, target, identity and generation are replaced as one record,
    /// so readers never observe a client paired with a mismatched identity.
    pub fn install_client_with_identity(
        &self,
        connection_id: &str,
        client: SharedNeovimClient,
        identity: Option<InstanceIdentity>,
    ) -> u64 {
        let stale_generation = self
            .stale_connections
            .get(connection_id)
            .map(|entry| entry.value().generation);
        if let Some(previous) = self
            .nvim_clients
            .get(connection_id)
            .map(|entry| entry.value().generation)
        {
            self.subscriptions
                .cancel_connection_sync(connection_id, Some(previous));
        }
        let mut entry = self
            .nvim_clients
            .entry(connection_id.to_string())
            .or_insert_with(|| ConnectionRecord {
                client: Arc::clone(&client),
                target: None,
                generation: stale_generation.unwrap_or(0),
                identity: None,
                state: ConnectionState::Active,
                last_probe_ms: None,
            });
        let generation = entry.generation.saturating_add(1);
        let target = client.target();
        *entry = ConnectionRecord {
            client,
            target,
            generation,
            identity,
            state: ConnectionState::Active,
            last_probe_ms: Some(now_millis()),
        };
        // A successful install/reconnect clears any stale hint for this ID and
        // invalidates live authorizations bound to earlier generations.
        self.stale_connections.remove(connection_id);
        self.diagnosis.clear_connection(connection_id);
        let _ = self
            .debug_session
            .revoke_live_for_connection(connection_id, Some(generation));
        let _ = self
            .debug_session
            .invalidate_recordings_for_connection(connection_id, Some(generation));
        self.execution.invalidate_connection(connection_id, None);
        generation
    }

    /// A coherent snapshot of one connection (client, identity, generation).
    pub fn connection_snapshot(&self, connection_id: &str) -> Option<ConnectionSnapshot> {
        self.nvim_clients.get(connection_id).map(|entry| {
            let record = entry.value();
            ConnectionSnapshot {
                connection_id: connection_id.to_string(),
                client: Arc::clone(&record.client),
                target: record.target.clone(),
                generation: record.generation,
                identity: record.identity.clone(),
                state: record.state,
                last_probe_ms: record.last_probe_ms,
            }
        })
    }

    /// Coherent snapshots of every connection, taken in one lock pass.
    pub fn connection_snapshots(&self) -> Vec<ConnectionSnapshot> {
        self.nvim_clients
            .iter()
            .map(|entry| {
                let record = entry.value();
                ConnectionSnapshot {
                    connection_id: entry.key().clone(),
                    client: Arc::clone(&record.client),
                    target: record.target.clone(),
                    generation: record.generation,
                    identity: record.identity.clone(),
                    state: record.state,
                    last_probe_ms: record.last_probe_ms,
                }
            })
            .collect()
    }

    /// Update a record's identity only if it is still the expected generation.
    fn update_identity_if(&self, connection_id: &str, generation: u64, identity: InstanceIdentity) {
        if let Some(mut entry) = self.nvim_clients.get_mut(connection_id)
            && entry.generation == generation
        {
            entry.identity = Some(identity);
        }
    }

    /// Mark a record unresponsive only if it is still the expected generation.
    fn mark_unresponsive(&self, connection_id: &str, generation: u64) {
        if let Some(mut entry) = self.nvim_clients.get_mut(connection_id)
            && entry.generation == generation
        {
            entry.state = ConnectionState::Unresponsive;
        }
    }

    /// Mark a record active again only if it is still the expected generation.
    fn mark_active(&self, connection_id: &str, generation: u64) {
        if let Some(mut entry) = self.nvim_clients.get_mut(connection_id)
            && entry.generation == generation
        {
            entry.state = ConnectionState::Active;
        }
    }

    /// Record the time of the last completed probe for this generation.
    fn mark_probed_if(&self, connection_id: &str, generation: u64, probed_at: u64) {
        if let Some(mut entry) = self.nvim_clients.get_mut(connection_id)
            && entry.generation == generation
        {
            entry.last_probe_ms = Some(probed_at);
        }
    }

    /// Probe every connection with a bounded read-only identity call, then
    /// reconcile the registry: confirmed-dead records are removed (only when
    /// still at the probed generation), timed-out records are kept and marked
    /// `Unresponsive`, and live records get their identity refreshed.
    ///
    /// Returns one status per connection that still exists (alive or
    /// unresponsive); confirmed-dead connections are absent from the result.
    pub async fn refresh_connection_liveness(&self) -> Vec<ConnectionStatus> {
        let snapshots = self.connection_snapshots();
        let mut statuses = Vec::with_capacity(snapshots.len());
        for snap in snapshots {
            let scope = snap
                .target
                .as_deref()
                .map(identity_scope_for)
                .unwrap_or(IdentityScope::Local);
            match crate::neovim::probe_identity(
                snap.client.as_ref(),
                scope,
                crate::server::debug::DEFAULT_PROBE_TIMEOUT,
            )
            .await
            {
                Ok(identity) => {
                    let probed_at = now_millis();
                    self.update_identity_if(&snap.connection_id, snap.generation, identity.clone());
                    self.mark_active(&snap.connection_id, snap.generation);
                    self.mark_probed_if(&snap.connection_id, snap.generation, probed_at);
                    statuses.push(ConnectionStatus {
                        connection_id: snap.connection_id,
                        target: snap.target,
                        generation: snap.generation,
                        identity: Some(identity),
                        state: ConnectionState::Active,
                        last_probe_ms: Some(probed_at),
                    });
                }
                Err(NeovimError::Timeout(_)) => {
                    let probed_at = now_millis();
                    self.mark_unresponsive(&snap.connection_id, snap.generation);
                    self.mark_probed_if(&snap.connection_id, snap.generation, probed_at);
                    statuses.push(ConnectionStatus {
                        connection_id: snap.connection_id,
                        target: snap.target,
                        generation: snap.generation,
                        identity: snap.identity,
                        state: ConnectionState::Unresponsive,
                        last_probe_ms: Some(probed_at),
                    });
                }
                Err(e) => {
                    debug!(
                        context_id = snap.connection_id,
                        "Connection confirmed dead during liveness refresh: {e}"
                    );
                    if let Some(removed) =
                        self.remove_connection_if(&snap.connection_id, snap.generation)
                    {
                        self.record_stale_connection(&snap.connection_id, &removed);
                        self.detach_traces(&snap.connection_id);
                    }
                }
            }
        }
        statuses
    }

    /// Remove the record only when it is still the expected generation.
    pub fn remove_connection_if(
        &self,
        connection_id: &str,
        generation: u64,
    ) -> Option<ConnectionRecord> {
        let removed = self
            .nvim_clients
            .remove_if(connection_id, |_, record| record.generation == generation)
            .map(|(_, record)| record);
        if removed.is_some() {
            self.subscriptions
                .cancel_connection_sync(connection_id, Some(generation));
            let _ = self
                .debug_session
                .revoke_live_for_connection(connection_id, Some(generation));
            let _ = self
                .debug_session
                .invalidate_recordings_for_connection(connection_id, None);
            self.execution
                .invalidate_connection(connection_id, Some(generation));
        }
        removed
    }

    /// Detach the traces of a connection in this session. Trace IDs are
    /// session-scoped, so the returned IDs can be stopped on the target.
    pub fn detach_traces(&self, connection_id: &str) -> Vec<String> {
        self.debug_session.detach_traces(connection_id)
    }

    /// Clear detached traces on a client that is about to be disconnected.
    pub async fn stop_traces_on_client(&self, connection_id: &str, client: &dyn NeovimClientTrait) {
        for trace_id in self.detach_traces(connection_id) {
            if let Err(e) = client
                .execute_lua_bounded(
                    crate::server::debug::LUA_TRACE,
                    vec![rmpv::Value::from(
                        serde_json::json!({ "op": "clear", "id": trace_id }).to_string(),
                    )],
                    crate::server::debug::DEFAULT_PROBE_TIMEOUT,
                )
                .await
            {
                debug!("Trace {trace_id} could not be cleared: {e}");
            }
        }
    }

    pub fn router(&self) -> &HybridToolRouter {
        &self.hybrid_router
    }

    /// Generate shorter connection ID with collision detection
    pub fn generate_shorter_connection_id(&self, target: &str) -> String {
        let full_hash = b3sum(target);
        let id_length = 7;

        // Try different starting positions in the hash for 7-char IDs
        for start in 0..=(full_hash.len().saturating_sub(id_length)) {
            let candidate = &full_hash[start..start + id_length];

            if let Some(existing) = self.nvim_clients.get(candidate) {
                // Check if the existing connection has the same target
                let same_target = existing.target.as_deref() == Some(target)
                    || existing.client.target().as_deref() == Some(target);
                if same_target {
                    // Same target, return existing connection ID (connection replacement)
                    return candidate.to_string();
                }
                // Different target, continue looking for another ID
                continue;
            }

            // No existing connection with this ID, safe to use
            return candidate.to_string();
        }

        // Fallback to full hash if somehow all combinations are taken
        full_hash
    }

    /// Get connection by ID with proper error handling and stale connection detection
    pub fn get_connection(&self, connection_id: &str) -> Result<SharedNeovimClient, McpError> {
        self.get_connection_pinned(connection_id)
            .map(|pinned| pinned.client)
    }

    /// Get a client together with the generation it was installed under.
    ///
    /// Callers that must not act on a different channel than the one they
    /// validated use this and compare `generation` against
    /// [`Self::connection_generation`] right before dispatching.
    pub fn get_connection_pinned(&self, connection_id: &str) -> Result<PinnedConnection, McpError> {
        for _ in 0..2 {
            let Some(record) = self
                .nvim_clients
                .get(connection_id)
                .map(|entry| entry.value().clone())
            else {
                let now = now_millis();
                if let Some(stale) = self.stale_connection_snapshot(connection_id, now) {
                    warn!(
                        context_id = connection_id,
                        "Connection is known stale: {connection_id}"
                    );
                    return Err(self.stale_connection_error(
                        connection_id,
                        stale.target,
                        stale.generation,
                        stale.identity,
                        stale.stale_at_ms,
                    ));
                }
                warn!(context_id = connection_id, "Connection not found");
                return Err(self.unknown_connection_error(connection_id));
            };
            if record.client.is_alive() {
                debug!(
                    context_id = connection_id,
                    "Connection found: {}", connection_id
                );
                return Ok(PinnedConnection {
                    connection_id: connection_id.to_string(),
                    client: record.client,
                    generation: record.generation,
                });
            }
            warn!(
                context_id = connection_id,
                "Stale connection detected, removing"
            );
            // Remove only the record we just inspected; a concurrent
            // reconnect may already have installed a newer generation.
            if let Some(removed) = self.remove_connection_if(connection_id, record.generation) {
                let now = now_millis();
                self.record_stale_connection_at(connection_id, &removed, now);
                self.detach_traces(connection_id);
                return Err(self.stale_connection_error(
                    connection_id,
                    removed.target.clone().or_else(|| removed.client.target()),
                    removed.generation,
                    removed.identity.clone(),
                    now,
                ));
            }
        }
        Err(McpError::invalid_request(
            format!(
                "Neovim connection for ID '{connection_id}' keeps changing state; please retry"
            ),
            Some(serde_json::json!({
                "connection_id": connection_id,
                "error_type": "stale_connection",
                "suggested_action": "reconnect",
                "auto_retry": false
            })),
        ))
    }

    /// Get dynamic connections info for LLM
    pub fn get_connections_instruction(&self) -> String {
        let mut instructions = String::from("## Connection Status\n\n");

        // Add connection status section

        if let Some(ref connect_mode) = self.connect_mode {
            instructions.push_str(&format!("Connection mode: `{}`\n\n", connect_mode));
        }

        // Show active connections with their IDs
        let connections: Vec<_> = self
            .nvim_clients
            .iter()
            .map(|entry| {
                let connection_id = entry.key();
                let target = entry
                    .value()
                    .target
                    .clone()
                    .or_else(|| entry.value().client.target())
                    .unwrap_or_else(|| "Unknown".to_string());
                format!(
                    "- **Connection ID: `{}`** → Target: `{}`",
                    connection_id, target
                )
            })
            .collect();

        if connections.is_empty() {
            instructions.push_str("**Active Connections:** None\n\n");
        } else {
            instructions.push_str("**Active Connections:**\n\n");
            for connection in connections {
                instructions.push_str(&format!("{}\n", connection));
            }
            instructions.push_str("\n**Ready to use!** You can immediately use any connection-aware tools with the connection IDs above.");
        }

        instructions
    }

    /// Register a connection-specific tool with clean name
    pub fn register_dynamic_tool(
        &self,
        connection_id: &str,
        tool: DynamicToolBox,
    ) -> Result<(), McpError> {
        self.hybrid_router
            .register_dynamic_tool(connection_id, tool)
    }

    /// Remove all dynamic tools for a connection
    pub fn unregister_dynamic_tools(&self, connection_id: &str) {
        self.hybrid_router.unregister_dynamic_tools(connection_id)
    }

    /// Get count of dynamic tools for a connection
    pub fn get_dynamic_tool_count(&self, connection_id: &str) -> usize {
        self.hybrid_router.get_connection_tool_count(connection_id)
    }

    pub async fn discover_and_register_lua_tools(&self) -> Result<(), McpError> {
        let records: Vec<(String, SharedNeovimClient)> = self
            .nvim_clients
            .iter()
            .map(|entry| (entry.key().clone(), Arc::clone(&entry.value().client)))
            .collect();
        for (connection_id, client) in records {
            debug!(context_id = connection_id, "Discovering Lua tools");
            lua_tools::discover_and_register_lua_tools(self, &connection_id, client.as_ref())
                .await?;
        }
        Ok(())
    }

    /// Snapshot the current connections as startup targets for later sessions.
    fn startup_targets(&self) -> Vec<StartupTarget> {
        self.connection_snapshots()
            .into_iter()
            .filter_map(|snap| {
                let target = snap.target.or_else(|| snap.client.target())?;
                Some(StartupTarget {
                    target,
                    identity: snap.identity,
                })
            })
            .collect()
    }

    /// Server instance for a new HTTP session.
    ///
    /// Each session owns its connection registry, dynamic tools, and debug
    /// records. It reconnects the captured startup targets on first use, so it
    /// never inherits another session's live handles or manual bindings.
    pub fn server_for_http_session(&self) -> Self {
        let targets = self
            .startup
            .as_ref()
            .map(|startup| startup.targets.clone())
            .unwrap_or_else(|| self.startup_targets());
        let mut server = NeovimMcpServer::with_connect_mode(self.connect_mode.clone())
            .with_prompt_recovery(self.prompt_recovery_grant);
        server.tool_groups = self.tool_groups.clone();
        if !targets.is_empty() {
            server.startup = Some(Arc::new(SessionStartup {
                targets,
                gate: tokio::sync::Mutex::new(()),
                attempted: AtomicBool::new(false),
            }));
        }
        server
    }

    /// Capture the current connections as startup targets, then close the
    /// template's own channels so it holds no long-lived connections.
    pub async fn capture_startup_targets_and_disconnect(&mut self) {
        let targets = self.startup_targets();
        if targets.is_empty() {
            return;
        }
        self.startup = Some(Arc::new(SessionStartup {
            targets,
            gate: tokio::sync::Mutex::new(()),
            attempted: AtomicBool::new(false),
        }));
        for snap in self.connection_snapshots() {
            if self
                .remove_connection_if(&snap.connection_id, snap.generation)
                .is_some()
            {
                self.detach_traces(&snap.connection_id);
            }
            let _ = snap.client.disconnect().await;
        }
    }

    /// Reconnect the captured startup targets on a session's first access.
    ///
    /// The captured identity is verified before installing the new channel, so
    /// an address that has since been reused by a different process is refused
    /// instead of being silently inherited.
    pub async fn ensure_startup_connections(&self) {
        let Some(startup) = self.startup.as_ref() else {
            return;
        };
        let _guard = startup.gate.lock().await;
        if startup.attempted.swap(true, Ordering::SeqCst) {
            return;
        }
        for target in &startup.targets {
            let connection_id = self.generate_shorter_connection_id(&target.target);
            if self.nvim_clients.contains_key(&connection_id) {
                continue;
            }
            let client = match connect_target(&target.target).await {
                Ok(client) => client,
                Err(e) => {
                    warn!(
                        connection_target = %target.target,
                        "HTTP session could not reconnect startup target: {e}"
                    );
                    continue;
                }
            };
            let identity = match crate::neovim::probe_identity(
                client.as_ref(),
                identity_scope_for(&target.target),
                crate::server::debug::DEFAULT_PROBE_TIMEOUT,
            )
            .await
            {
                Ok(identity) => identity,
                Err(e) => {
                    warn!(
                        connection_target = %target.target,
                        "HTTP session startup target probe failed: {e}"
                    );
                    let _ = client.disconnect().await;
                    continue;
                }
            };
            if let Some(expected) = &target.identity
                && !startup_identity_matches(expected, &identity)
            {
                warn!(
                    connection_target = %target.target,
                    "Refusing to inherit startup target: identity changed since service start"
                );
                let _ = client.disconnect().await;
                continue;
            }
            self.install_client_with_identity(&connection_id, client, Some(identity));
        }
    }

    /// Whether this session auto-connects and therefore auto-refreshes.
    pub fn is_auto_mode(&self) -> bool {
        self.connect_mode.as_deref() == Some("auto")
    }

    /// Forget any pending auto-recovery state for a connection ID.
    pub fn clear_recovery_state(&self, connection_id: &str) {
        self.auto_recovery.attempts.remove(connection_id);
        self.stale_connections.remove(connection_id);
    }

    /// Clear a stale hint explicitly (for example an explicit disconnect).
    pub fn clear_stale_connection(&self, connection_id: &str) -> Option<StaleConnectionInfo> {
        self.stale_connections
            .remove(connection_id)
            .map(|(_, stale)| StaleConnectionInfo {
                target: stale.target,
                generation: stale.generation,
            })
    }

    /// Whether the binding is still in the same stale state: no live record
    /// and no newer stale generation. Guards recovery against a concurrent
    /// install or reconnect of the same ID.
    fn stale_generation_current(&self, connection_id: &str, stale_generation: u64) -> bool {
        if self.connection_generation(connection_id).is_some() {
            return false;
        }
        self.stale_connection_snapshot(connection_id, now_millis())
            .is_some_and(|stale| stale.generation == stale_generation)
    }

    fn recovery_ready(&self, connection_id: &str, now: u64) -> bool {
        match self.auto_recovery.attempts.get(connection_id) {
            Some(entry) => {
                entry.attempt < AUTO_RECOVERY_MAX_ATTEMPTS && now >= entry.next_attempt_ms
            }
            None => true,
        }
    }

    /// Record a failed auto-recovery and schedule the next attempt with
    /// exponential backoff. Returns `true` once the attempt budget is spent.
    fn record_failed_attempt(&self, connection_id: &str, now: u64) -> bool {
        let mut entry = self
            .auto_recovery
            .attempts
            .entry(connection_id.to_string())
            .or_insert(RecoveryAttempt {
                attempt: 0,
                next_attempt_ms: now,
            });
        let attempt = entry.attempt.saturating_add(1);
        entry.attempt = attempt;
        if attempt >= AUTO_RECOVERY_MAX_ATTEMPTS {
            entry.next_attempt_ms = u64::MAX;
            true
        } else {
            let delay = Backoff::new(AUTO_RECOVERY_BASE, AUTO_RECOVERY_CAP)
                .delay_for(attempt - 1)
                .as_millis() as u64;
            entry.next_attempt_ms = now.saturating_add(delay);
            false
        }
    }

    /// Re-establish a dead binding under the same connection ID, using only a
    /// verified identity match from a fresh discovery round.
    ///
    /// The binding is replaced only when it is still at the probed generation,
    /// so an explicit disconnect or a concurrent replacement is never undone.
    async fn recover_connection(
        &self,
        connection_id: &str,
        snapshot: &ConnectionSnapshot,
    ) -> Result<ConnectionSnapshot, McpError> {
        let Some(expected) = snapshot.identity.clone() else {
            return Err(McpError::invalid_request(
                "Cannot recover this binding: its identity was never verified",
                Some(serde_json::json!({
                    "connection_id": connection_id,
                    "error_type": "unknown_identity",
                })),
            ));
        };

        // A binding that was explicitly disconnected or replaced must never be
        // resurrected, so refuse before doing any costly discovery.
        if self.connection_generation(connection_id) != Some(snapshot.generation) {
            return Err(McpError::invalid_request(
                "The binding changed during recovery; it was left untouched",
                Some(serde_json::json!({
                    "connection_id": connection_id,
                    "error_type": "binding_changed",
                })),
            ));
        }

        let report = discover_instances(&DiscoveryOptions {
            all_projects: true,
            ..Default::default()
        })
        .await;
        let Some(target) = pick_recovery_target(&expected, &report.instances) else {
            return Err(McpError::invalid_request(
                "No instance with the original identity is currently visible",
                Some(serde_json::json!({
                    "connection_id": connection_id,
                    "error_type": "no_matching_instance",
                    "warnings": report.warnings,
                })),
            ));
        };

        let connect_lock = self.connect_lock(&target);
        let _guard = connect_lock.lock().await;

        let binding_unchanged =
            || self.connection_generation(connection_id) == Some(snapshot.generation);
        if !binding_unchanged() {
            return Err(McpError::invalid_request(
                "The binding changed during recovery; it was left untouched",
                Some(serde_json::json!({
                    "connection_id": connection_id,
                    "error_type": "binding_changed",
                })),
            ));
        }

        let client = connect_target(&target).await?;
        let identity = match crate::neovim::probe_identity(
            client.as_ref(),
            identity_scope_for(&target),
            crate::server::debug::DEFAULT_PROBE_TIMEOUT,
        )
        .await
        {
            Ok(identity) => identity,
            Err(e) => {
                let _ = client.disconnect().await;
                return Err(e.into());
            }
        };

        if !binding_unchanged() {
            let _ = client.disconnect().await;
            return Err(McpError::invalid_request(
                "The binding changed during recovery; it was left untouched",
                Some(serde_json::json!({
                    "connection_id": connection_id,
                    "error_type": "binding_changed",
                })),
            ));
        }
        if !startup_identity_matches(&expected, &identity) {
            let _ = client.disconnect().await;
            return Err(McpError::invalid_request(
                "The recovered target no longer matches the original identity",
                Some(serde_json::json!({
                    "connection_id": connection_id,
                    "error_type": "identity_mismatch",
                })),
            ));
        }

        self.stop_traces_on_client(connection_id, snapshot.client.as_ref())
            .await;
        self.install_client_with_identity(connection_id, client, Some(identity));
        let _ = snapshot.client.disconnect().await;

        self.connection_snapshot(connection_id).ok_or_else(|| {
            McpError::internal_error(
                "The recovered binding disappeared immediately after install",
                Some(serde_json::json!({ "connection_id": connection_id })),
            )
        })
    }

    /// Recover a connection ID whose dead record was already removed and kept
    /// in the short-lived stale registry. Uses the stored verified identity and
    /// refuses to overwrite a newer generation installed concurrently.
    async fn recover_stale_connection(
        &self,
        connection_id: &str,
        stale: &StaleConnection,
    ) -> Result<ConnectionSnapshot, McpError> {
        let Some(expected) = stale.identity.clone() else {
            return Err(McpError::invalid_request(
                "Cannot recover this binding: its identity was never verified",
                Some(serde_json::json!({
                    "connection_id": connection_id,
                    "error_type": "unknown_identity",
                })),
            ));
        };

        if !self.stale_generation_current(connection_id, stale.generation) {
            return Err(McpError::invalid_request(
                "The binding changed during recovery; it was left untouched",
                Some(serde_json::json!({
                    "connection_id": connection_id,
                    "error_type": "binding_changed",
                })),
            ));
        }

        let report = discover_instances(&DiscoveryOptions {
            all_projects: true,
            ..Default::default()
        })
        .await;
        let Some(target) = pick_recovery_target(&expected, &report.instances) else {
            return Err(McpError::invalid_request(
                "No instance with the original identity is currently visible",
                Some(serde_json::json!({
                    "connection_id": connection_id,
                    "error_type": "no_matching_instance",
                    "warnings": report.warnings,
                })),
            ));
        };

        let connect_lock = self.connect_lock(&target);
        let _guard = connect_lock.lock().await;

        if !self.stale_generation_current(connection_id, stale.generation) {
            return Err(McpError::invalid_request(
                "The binding changed during recovery; it was left untouched",
                Some(serde_json::json!({
                    "connection_id": connection_id,
                    "error_type": "binding_changed",
                })),
            ));
        }

        let client = connect_target(&target).await?;
        let identity = match crate::neovim::probe_identity(
            client.as_ref(),
            identity_scope_for(&target),
            crate::server::debug::DEFAULT_PROBE_TIMEOUT,
        )
        .await
        {
            Ok(identity) => identity,
            Err(e) => {
                let _ = client.disconnect().await;
                return Err(e.into());
            }
        };

        if !self.stale_generation_current(connection_id, stale.generation) {
            let _ = client.disconnect().await;
            return Err(McpError::invalid_request(
                "The binding changed during recovery; it was left untouched",
                Some(serde_json::json!({
                    "connection_id": connection_id,
                    "error_type": "binding_changed",
                })),
            ));
        }
        if !startup_identity_matches(&expected, &identity) {
            let _ = client.disconnect().await;
            return Err(McpError::invalid_request(
                "The recovered target no longer matches the original identity",
                Some(serde_json::json!({
                    "connection_id": connection_id,
                    "error_type": "identity_mismatch",
                })),
            ));
        }

        self.install_client_with_identity(connection_id, client, Some(identity));
        self.connection_snapshot(connection_id).ok_or_else(|| {
            McpError::internal_error(
                "The recovered binding disappeared immediately after install",
                Some(serde_json::json!({ "connection_id": connection_id })),
            )
        })
    }

    /// Explicit recovery for the `reconnect` tool: probe the current channel
    /// first, and only replace it once it is confirmed dead.
    pub async fn reconnect_connection(
        &self,
        connection_id: &str,
    ) -> Result<serde_json::Value, McpError> {
        let Some(snapshot) = self.connection_snapshot(connection_id) else {
            let Some(stale) = self.stale_connection_snapshot(connection_id, now_millis()) else {
                return Err(self.unknown_connection_error(connection_id));
            };
            let recovered = self.recover_stale_connection(connection_id, &stale).await?;
            return Ok(serde_json::json!({
                "connection_id": connection_id,
                "status": "reconnected",
                "target": recovered.target,
                "generation": recovered.generation,
                "identity": recovered.identity,
            }));
        };
        let scope = snapshot
            .target
            .as_deref()
            .map(identity_scope_for)
            .unwrap_or(IdentityScope::Local);

        match crate::neovim::probe_identity(
            snapshot.client.as_ref(),
            scope,
            crate::server::debug::DEFAULT_PROBE_TIMEOUT,
        )
        .await
        {
            Ok(identity) => {
                let probed_at = now_millis();
                self.update_identity_if(connection_id, snapshot.generation, identity);
                self.mark_active(connection_id, snapshot.generation);
                self.mark_probed_if(connection_id, snapshot.generation, probed_at);
                Ok(serde_json::json!({
                    "connection_id": connection_id,
                    "status": "already_active",
                    "generation": snapshot.generation,
                }))
            }
            Err(NeovimError::Timeout(_)) => Err(McpError::internal_error(
                "The connection timed out; it may still recover, so no replacement was attempted",
                Some(serde_json::json!({
                    "connection_id": connection_id,
                    "error_type": "unresponsive",
                    "suggested_action": "retry",
                })),
            )),
            Err(_) => {
                let recovered = self.recover_connection(connection_id, &snapshot).await?;
                Ok(serde_json::json!({
                    "connection_id": connection_id,
                    "status": "reconnected",
                    "target": recovered.target,
                    "generation": recovered.generation,
                    "identity": recovered.identity,
                }))
            }
        }
    }

    /// Auto mode only: low-frequency liveness refresh with bounded recovery.
    ///
    /// Called on tool/resource access. Rounds do not overlap (a held gate makes
    /// later callers skip), and only an identity match can restore a binding.
    pub async fn refresh_auto_connections(&self) {
        if !self.is_auto_mode() {
            return;
        }
        let Ok(_guard) = self.auto_recovery.gate.try_lock() else {
            return;
        };
        let now = now_millis();
        let last = self.auto_recovery.last_round_ms.load(Ordering::SeqCst);
        if now.saturating_sub(last) < AUTO_REFRESH_INTERVAL_MS {
            return;
        }
        self.auto_recovery
            .last_round_ms
            .store(now, Ordering::SeqCst);

        for snap in self.connection_snapshots() {
            let scope = snap
                .target
                .as_deref()
                .map(identity_scope_for)
                .unwrap_or(IdentityScope::Local);
            match crate::neovim::probe_identity(
                snap.client.as_ref(),
                scope,
                crate::server::debug::DEFAULT_PROBE_TIMEOUT,
            )
            .await
            {
                Ok(identity) => {
                    let probed_at = now_millis();
                    self.update_identity_if(&snap.connection_id, snap.generation, identity);
                    self.mark_active(&snap.connection_id, snap.generation);
                    self.mark_probed_if(&snap.connection_id, snap.generation, probed_at);
                    self.auto_recovery.attempts.remove(&snap.connection_id);
                }
                Err(NeovimError::Timeout(_)) => {
                    let probed_at = now_millis();
                    self.mark_unresponsive(&snap.connection_id, snap.generation);
                    self.mark_probed_if(&snap.connection_id, snap.generation, probed_at);
                }
                Err(e) => {
                    debug!(
                        context_id = snap.connection_id,
                        "Auto mode confirmed a dead binding: {e}"
                    );
                    if snap.identity.is_none() {
                        // No verified identity means no safe recovery evidence.
                        if let Some(removed) =
                            self.remove_connection_if(&snap.connection_id, snap.generation)
                        {
                            self.record_stale_connection(&snap.connection_id, &removed);
                            self.detach_traces(&snap.connection_id);
                        }
                        self.auto_recovery.attempts.remove(&snap.connection_id);
                        continue;
                    }
                    if !self.recovery_ready(&snap.connection_id, now) {
                        continue;
                    }
                    match self.recover_connection(&snap.connection_id, &snap).await {
                        Ok(_) => {
                            self.auto_recovery.attempts.remove(&snap.connection_id);
                        }
                        Err(err) => {
                            debug!(
                                context_id = snap.connection_id,
                                "Auto recovery attempt failed: {err}"
                            );
                            if self.record_failed_attempt(&snap.connection_id, now) {
                                // Budget spent: stop recovery and drop the dead
                                // binding instead of leaving a ghost record.
                                if let Some(removed) =
                                    self.remove_connection_if(&snap.connection_id, snap.generation)
                                {
                                    self.record_stale_connection(&snap.connection_id, &removed);
                                    self.detach_traces(&snap.connection_id);
                                }
                                self.auto_recovery.attempts.remove(&snap.connection_id);
                            }
                        }
                    }
                }
            }
        }
    }

    pub(crate) async fn setup_new_client(
        &self,
        connection_id: &String,
        client: SharedNeovimClient,
        expected: Option<&ExpectedIdentity>,
        ctx: &RequestContext<RoleServer>,
    ) -> Result<(), McpError> {
        let context_id = request_context_id(ctx, "setup_client");
        let mut should_notify = self.nvim_clients.is_empty();
        info!(context_id = %context_id, "Registering new client: {}", connection_id);

        let target = client.target().unwrap_or_default();
        let identity = crate::neovim::probe_identity(
            client.as_ref(),
            identity_scope_for(&target),
            crate::server::debug::DEFAULT_PROBE_TIMEOUT,
        )
        .await
        .ok();

        if let Some(expected) = expected
            && !expected.is_empty()
        {
            let Some(identity) = identity.as_ref() else {
                let _ = client.disconnect().await;
                return Err(McpError::internal_error(
                    "Could not verify the target's identity before binding; disconnect it explicitly to replace the binding",
                    None,
                ));
            };
            if !expected.matches(identity) {
                let observed = serde_json::to_value(identity).unwrap_or_default();
                let _ = client.disconnect().await;
                return Err(McpError::invalid_params(
                    "Target identity does not match the expected instance",
                    Some(serde_json::json!({
                        "expected": {
                            "pid": expected.pid,
                            "servername": expected.servername,
                        },
                        "observed": observed,
                    })),
                ));
            }
        }

        // Discover and register Lua tools for this connection
        if let Err(e) =
            lua_tools::discover_and_register_lua_tools(self, connection_id, client.as_ref()).await
        {
            tracing::warn!(
                context_id = %context_id,
                "Failed to discover Lua tools for connection '{}': {}",
                connection_id,
                e
            );
        } else {
            should_notify = true;
        }

        self.install_client_with_identity(connection_id, client, identity);

        if should_notify {
            ctx.peer
                .notify_tool_list_changed()
                .await
                .unwrap_or_else(|e| {
                    tracing::warn!(
                        context_id = %context_id,
                        "Failed to notify tool list changed for connection '{}': {}",
                        connection_id,
                        e
                    );
                });
        }

        info!(context_id = %context_id, "Client registered, total connections: {}", self.nvim_clients.len());

        Ok(())
    }
}

impl Default for NeovimMcpServer {
    fn default() -> Self {
        Self::new()
    }
}

/// Generate BLAKE3 hash from input string
pub fn b3sum(input: &str) -> String {
    blake3::hash(input.as_bytes()).to_hex().to_string()
}

/// Unix milliseconds, used for probe timestamps.
fn now_millis() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as u64)
        .unwrap_or(0)
}

/// Get git root directory
#[allow(dead_code)]
fn get_git_root() -> Option<String> {
    let output = Command::new("git")
        .args(["rev-parse", "--show-toplevel"])
        .output()
        .ok()?;

    if output.status.success() {
        let result = String::from_utf8(output.stdout).ok()?;
        Some(result.trim().to_string())
    } else {
        None
    }
}

/// Whether a socket file currently accepts a connection.
///
/// Discovery only enumerates and probes; it never deletes files. Unix
/// candidates are checked by file type first: regular files and symlinks are
/// skipped, and a failed probe is skipped with a logged reason. Cleanup of
/// stale socket files belongs to whoever created them.
#[cfg(unix)]
fn is_live_socket_target(target: &str) -> bool {
    use std::os::unix::fs::FileTypeExt;
    let path = Path::new(target);
    match std::fs::symlink_metadata(path) {
        Ok(metadata) => {
            let file_type = metadata.file_type();
            if file_type.is_symlink() {
                debug!("Skipping symlink discovery candidate {target}");
                return false;
            }
            if !file_type.is_socket() {
                debug!("Skipping non-socket discovery candidate {target}");
                return false;
            }
        }
        Err(err) => {
            debug!("Skipping unreadable discovery candidate {target}: {err}");
            return false;
        }
    }
    match std::os::unix::net::UnixStream::connect(target) {
        Ok(stream) => {
            drop(stream);
            true
        }
        Err(err) => {
            debug!("Skipping unreachable Neovim socket {target}: {err}");
            false
        }
    }
}

#[cfg(not(unix))]
fn is_live_socket_target(_target: &str) -> bool {
    true
}

/// Enumerate live Neovim addresses from every discovery source.
///
/// This is the synchronous, unverified view used by `get_targets`: it lists
/// plugin and native runtime sockets that currently accept a connection. Use
/// [`crate::neovim::discover_instances`] when identity and project filtering
/// are required.
pub fn find_get_all_targets() -> Vec<String> {
    live_targets_from(&DiscoveryOptions {
        all_projects: true,
        ..Default::default()
    })
}

/// Enumerate live targets from the given discovery sources without probing
/// identity and without deleting any candidate path.
fn live_targets_from(options: &DiscoveryOptions) -> Vec<String> {
    let (candidates, warnings) = crate::neovim::discovery::candidate_targets(options);
    for warning in warnings {
        debug!("Neovim discovery: {warning}");
    }
    candidates
        .into_iter()
        .filter(|candidate| {
            debug!(
                connection_target = %candidate.target,
                source = ?candidate.source,
                "Discovered Neovim candidate"
            );
            is_live_socket_target(&candidate.target)
        })
        .map(|candidate| candidate.target)
        .collect()
}

/// Get current project root directory
/// Tries git root first, falls back to current working directory
fn get_current_project_root() -> String {
    // Try git root first
    if let Some(git_root) = get_git_root() {
        return git_root;
    }

    // Fallback to current working directory
    std::env::current_dir()
        .unwrap_or_else(|err| {
            warn!("Failed to get current working directory: {}", err);
            std::path::PathBuf::from("<unknown project root>")
        })
        .to_string_lossy()
        .to_string()
}

/// Escape path for use in filename by replacing problematic characters
/// Matches the Lua plugin behavior: replaces '/' with '%'
#[cfg(test)]
fn escape_path(path: &str) -> String {
    path.trim().replace("/", "%")
}

/// Split a plugin socket filename stem into its escaped project root and PID.
///
/// The plugin names sockets `nvim-mcp.<escaped_root>.<pid>.sock`. The PID is
/// the trailing all-digit component; the escaped root is everything before it
/// (and may itself contain dots and digits, e.g. `/a/b.c` → `%a%b.c`).
/// Returns `None` when the filename does not end in a numeric PID.
#[cfg(test)]
fn split_plugin_socket_name(file_name: &str) -> Option<(&str, &str)> {
    let stem = file_name.strip_prefix("nvim-mcp.")?.strip_suffix(".sock")?;
    let (escaped_root, pid) = stem.rsplit_once('.')?;
    if pid.is_empty() || !pid.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    Some((escaped_root, pid))
}

/// Whether a plugin socket filename belongs to `escaped_project_root`.
///
/// The comparison is exact over the whole escaped root so a project at `/a`
/// never matches `/a.other`, and `a/b` never matches `a.other/b`.
#[cfg(test)]
fn socket_belongs_to_project(file_name: &str, escaped_project_root: &str) -> bool {
    split_plugin_socket_name(file_name)
        .is_some_and(|(escaped_root, _pid)| escaped_root == escaped_project_root)
}

/// Find nvim-mcp socket targets for the current project only.
///
/// Globs every plugin socket and keeps only the ones whose escaped root is
/// exactly the current project root. This deliberately avoids embedding the
/// project path into the glob pattern, which previously let `/a` match
/// `/a.other` through the trailing `*`.
#[cfg(test)]
fn find_targets_for_current_project_in(temp_dir: &Path) -> Vec<String> {
    let current_project_root = get_current_project_root();
    let escaped_project_root = escape_path(&current_project_root);

    let temp_dir = temp_dir.to_string_lossy();
    let pattern = format!("{temp_dir}/nvim-mcp.*.sock");

    match glob::glob(&pattern) {
        Ok(paths) => paths
            .filter_map(|entry| {
                let path = entry.ok()?;
                let file_name = path.file_name()?.to_str()?;
                socket_belongs_to_project(file_name, &escaped_project_root)
                    .then(|| path.to_string_lossy().to_string())
            })
            .filter(|target| is_live_socket_target(target))
            .collect(),
        Err(e) => {
            warn!(
                "Glob error while searching for Neovim sockets with pattern '{}': {}",
                pattern, e
            );
            Vec::new()
        }
    }
}

/// Whether two absolute paths refer to the same root directory.
fn same_path_root(a: &str, b: &str) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(ca), Ok(cb)) => ca == cb,
        _ => a == b,
    }
}

/// Read the instance's current working directory over an established channel.
async fn instance_working_directory(client: &dyn NeovimClientTrait) -> Option<String> {
    match client.execute_lua("return vim.fn.getcwd()").await {
        Ok(value) => value.as_str().map(|s| s.to_string()),
        Err(_) => None,
    }
}

/// Connect to a single target and return the connection ID
/// Reusable for both auto-connect and specific target modes
pub async fn auto_connect_single_target(
    server: &NeovimMcpServer,
    target: &str,
) -> Result<String, NeovimError> {
    auto_connect_single_target_with(server, target, None).await
}

/// Connect to a single target, optionally verifying its working directory.
///
/// `expected_working_dir`, when set, is compared against the instance's live
/// `getcwd()` before the client is installed. This resolves escaped-root
/// collisions: `/a/b` and `/a%b` both escape to `%a%b`, so the filename alone
/// cannot disambiguate them.
pub async fn auto_connect_single_target_with(
    server: &NeovimMcpServer,
    target: &str,
    expected_working_dir: Option<&str>,
) -> Result<String, NeovimError> {
    let connection_id = server.generate_shorter_connection_id(target);

    // Serialize installs per target so a stale connect attempt can never
    // overwrite a newer generation.
    let connect_lock = server.connect_lock(target);
    let _guard = connect_lock.lock().await;

    // Fast path: this exact target is already connected and live.
    let previous = server.connection_snapshot(&connection_id).filter(|snap| {
        snap.target.as_deref() == Some(target) || snap.client.target().as_deref() == Some(target)
    });
    if let Some(snap) = previous.as_ref()
        && snap.client.is_alive()
    {
        debug!("Already connected to {target} with ID {connection_id}");
        return Ok(connection_id);
    }

    // Connect and verify the new channel before disturbing the old one, so a
    // failed dial or verification leaves the healthy old connection in place.
    let client = connect_target(target).await?;

    if let Some(expected) = expected_working_dir
        && !instance_working_directory(client.as_ref())
            .await
            .is_some_and(|cwd| same_path_root(&cwd, expected))
    {
        let _ = client.disconnect().await;
        return Err(NeovimError::Connection(format!(
            "target {target} working directory does not match {expected}"
        )));
    }

    let identity = match crate::neovim::probe_identity(
        client.as_ref(),
        identity_scope_for(target),
        crate::server::debug::DEFAULT_PROBE_TIMEOUT,
    )
    .await
    {
        Ok(identity) => identity,
        Err(e) => {
            let _ = client.disconnect().await;
            return Err(e);
        }
    };

    // Atomic commit: the new client, target, identity and generation land
    // together, so a reader never sees a client paired with a stale identity.
    server.install_client_with_identity(&connection_id, client, Some(identity));

    // Only now tear down the previous connection, once its replacement is
    // committed and usable.
    if let Some(old_client) = previous.map(|snap| snap.client) {
        debug!("Disconnecting old connection for {target}");
        server
            .stop_traces_on_client(&connection_id, old_client.as_ref())
            .await;
        let _ = old_client.disconnect().await;
    }

    debug!("Successfully connected to {target} with ID {connection_id}");
    Ok(connection_id)
}

/// Auto-connect to every verified Neovim instance in the current project.
///
/// Candidates come from explicit addresses, `$NVIM`, the plugin socket
/// directory, and the user's Neovim runtime directory. Each candidate is
/// verified over a bounded read-only probe and filtered by the instance's live
/// working directory, so a stale or unrelated socket is never attached.
pub async fn auto_connect_current_project_targets(
    server: &NeovimMcpServer,
) -> Result<Vec<String>, Vec<(String, String)>> {
    let current_project = get_current_project_root();
    auto_connect_project_with(
        server,
        &DiscoveryOptions {
            project_root: Some(current_project),
            ..Default::default()
        },
    )
    .await
}

/// Auto-connect using an explicit discovery configuration.
///
/// The caller must set `options.project_root`; tests use the directory seams
/// to keep discovery away from the developer's real editor sockets.
async fn auto_connect_project_with(
    server: &NeovimMcpServer,
    options: &DiscoveryOptions,
) -> Result<Vec<String>, Vec<(String, String)>> {
    let current_project = options
        .project_root
        .clone()
        .unwrap_or_else(get_current_project_root);
    let report = discover_instances(options).await;

    for warning in &report.warnings {
        warn!("Neovim discovery: {warning}");
    }
    if !report.complete {
        warn!("Neovim discovery returned a partial list; some instances may be missing");
    }

    if report.instances.is_empty() {
        info!("No Neovim instances found for current project: {current_project}");
        return Ok(Vec::new());
    }

    info!(
        "Found {} Neovim instances for current project: {current_project}",
        report.instances.len()
    );

    let mut successful_connections = Vec::new();
    let mut failed_connections = Vec::new();

    for instance in report.instances {
        let target = instance.target;
        match auto_connect_single_target_with(server, &target, Some(&current_project)).await {
            Ok(connection_id) => {
                successful_connections.push(connection_id);
                info!("Auto-connected to project Neovim instance: {target}");
            }
            Err(e) => {
                failed_connections.push((target.clone(), e.to_string()));
                warn!("Failed to auto-connect to {target}: {e}");
            }
        }
    }

    if successful_connections.is_empty() && !failed_connections.is_empty() {
        Err(failed_connections)
    } else {
        Ok(successful_connections)
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    /// Socket paths must fit in `sockaddr_un` (~104 bytes on macOS), so keep
    /// isolated fixtures in a short directory under `/tmp`.
    fn short_tempdir() -> tempfile::TempDir {
        tempfile::Builder::new()
            .prefix("nm")
            .tempdir_in("/tmp")
            .expect("short isolated temp dir")
    }

    use async_trait::async_trait;
    use rmpv::Value;

    use super::*;
    use crate::neovim::{
        DocumentIdentifier, NeovimError, Position,
        client::{BufferInfo, NavigateResult, Notification},
    };

    /// Distinct numeric tail per call, so each test socket ends in a unique PID.
    fn next_test_pid() -> u64 {
        use std::sync::atomic::{AtomicU64, Ordering};
        static COUNTER: AtomicU64 = AtomicU64::new(900_000_000);
        COUNTER.fetch_add(1, Ordering::Relaxed)
    }

    #[test]
    fn test_classify_target_distinguishes_tcp_from_path() {
        assert_eq!(classify_target("127.0.0.1:6666"), TargetKind::Tcp);
        assert_eq!(classify_target("192.168.1.1:9000"), TargetKind::Tcp);
        assert_eq!(classify_target("[::1]:6666"), TargetKind::Tcp);
        assert_eq!(classify_target("[2001:db8::1]:8080"), TargetKind::Tcp);
        assert_eq!(classify_target("localhost:8080"), TargetKind::Path);
        assert_eq!(classify_target("/tmp/nvim.sock"), TargetKind::Path);
        assert_eq!(classify_target("\\\\.\\pipe\\nvim"), TargetKind::Path);
    }

    #[test]
    fn test_split_plugin_socket_name_parses_escaped_root_and_pid() {
        assert_eq!(
            split_plugin_socket_name("nvim-mcp.%home%me.12345.sock"),
            Some(("%home%me", "12345"))
        );
        // The escaped root may contain dots and digits; only the trailing
        // all-digit component is the PID.
        assert_eq!(
            split_plugin_socket_name("nvim-mcp.%a%b.c.d1.42.sock"),
            Some(("%a%b.c.d1", "42"))
        );
        // Brackets in a project path stay in the escaped root.
        assert_eq!(
            split_plugin_socket_name("nvim-mcp.%home%[x].7.sock"),
            Some(("%home%[x]", "7"))
        );
        // A trailing component that is not a pure number is not a PID.
        assert_eq!(split_plugin_socket_name("nvim-mcp.%a%b.live.sock"), None);
        assert_eq!(split_plugin_socket_name("other.sock"), None);
    }

    #[test]
    fn test_socket_belongs_to_project_matches_exact_escaped_root() {
        // `/a` must not match `/a.other`.
        assert!(socket_belongs_to_project("nvim-mcp.%a.123.sock", "%a"));
        assert!(!socket_belongs_to_project(
            "nvim-mcp.%a.other.123.sock",
            "%a"
        ));
        assert!(!socket_belongs_to_project(
            "nvim-mcp.%a.other.123.sock",
            "%a.other.123"
        ));
        // `/a/b` must not match `/a/other/b` via the old trailing `*` glob.
        assert!(socket_belongs_to_project("nvim-mcp.%a%b.9.sock", "%a%b"));
        assert!(!socket_belongs_to_project(
            "nvim-mcp.%a%other%b.9.sock",
            "%a%b"
        ));
        // Escaped-root collision: `/a/b` and `/a%b` both escape to `%a%b`.
        // The filename alone cannot disambiguate; auto-connect verifies live.
        assert_eq!(escape_path("/a/b"), "%a%b");
        assert_eq!(escape_path("/a%b"), "%a%b");
        assert!(socket_belongs_to_project("nvim-mcp.%a%b.9.sock", "%a%b"));
    }

    struct StubClient {
        target: String,
    }

    #[async_trait]
    impl NeovimClientTrait for StubClient {
        fn target(&self) -> Option<String> {
            Some(self.target.clone())
        }

        fn is_alive(&self) -> bool {
            true // Stub is always alive
        }

        async fn disconnect(&self) -> Result<String, NeovimError> {
            Ok("disconnected".to_string())
        }

        async fn get_buffers(&self) -> Result<Vec<BufferInfo>, NeovimError> {
            Ok(Vec::new())
        }

        async fn execute_lua(&self, _code: &str) -> Result<Value, NeovimError> {
            Ok(Value::Nil)
        }

        async fn execute_lua_with_args(
            &self,
            _code: &str,
            _args: Vec<Value>,
        ) -> Result<Value, NeovimError> {
            Ok(Value::Nil)
        }

        async fn execute_lua_bounded(
            &self,
            _code: &str,
            _args: Vec<Value>,
            _timeout: std::time::Duration,
        ) -> Result<Value, NeovimError> {
            Ok(Value::Nil)
        }

        async fn wait_for_notification(
            &self,
            notification_name: &str,
            _timeout_ms: u64,
        ) -> Result<Notification, NeovimError> {
            Ok(Notification {
                name: notification_name.to_string(),
                args: Vec::new(),
                timestamp: std::time::SystemTime::now(),
            })
        }

        async fn navigate(
            &self,
            _document: DocumentIdentifier,
            _position: Position,
        ) -> Result<NavigateResult, NeovimError> {
            Ok(NavigateResult {
                path: self.target.clone(),
                line: 0,
                column: 0,
                buffer_id: None,
                window_id: None,
                focus_preserved: None,
                reused_window: None,
                created_window: None,
                centered: None,
            })
        }

        async fn read_document(
            &self,
            _document: DocumentIdentifier,
            _start: i64,
            _end: i64,
        ) -> Result<String, NeovimError> {
            Ok(String::new())
        }
    }

    // Stub client that is always dead (for testing stale connection pruning)
    struct DeadStubClient {
        target: String,
    }

    #[async_trait]
    impl NeovimClientTrait for DeadStubClient {
        fn target(&self) -> Option<String> {
            Some(self.target.clone())
        }

        fn is_alive(&self) -> bool {
            false // Always returns false to simulate dead connection
        }

        async fn disconnect(&self) -> Result<String, NeovimError> {
            Ok("disconnected".to_string())
        }

        async fn get_buffers(&self) -> Result<Vec<BufferInfo>, NeovimError> {
            Err(NeovimError::Connection("Dead connection".to_string()))
        }

        async fn execute_lua(&self, _code: &str) -> Result<Value, NeovimError> {
            Err(NeovimError::Connection("Dead connection".to_string()))
        }

        async fn execute_lua_with_args(
            &self,
            _code: &str,
            _args: Vec<Value>,
        ) -> Result<Value, NeovimError> {
            Err(NeovimError::Connection("Dead connection".to_string()))
        }

        async fn execute_lua_bounded(
            &self,
            _code: &str,
            _args: Vec<Value>,
            _timeout: std::time::Duration,
        ) -> Result<Value, NeovimError> {
            Err(NeovimError::Connection("Dead connection".to_string()))
        }

        async fn wait_for_notification(
            &self,
            notification_name: &str,
            _timeout_ms: u64,
        ) -> Result<Notification, NeovimError> {
            Ok(Notification {
                name: notification_name.to_string(),
                args: Vec::new(),
                timestamp: std::time::SystemTime::now(),
            })
        }

        async fn navigate(
            &self,
            _document: DocumentIdentifier,
            _position: Position,
        ) -> Result<NavigateResult, NeovimError> {
            Err(NeovimError::Connection("Dead connection".to_string()))
        }

        async fn read_document(
            &self,
            _document: DocumentIdentifier,
            _start: i64,
            _end: i64,
        ) -> Result<String, NeovimError> {
            Err(NeovimError::Connection("Dead connection".to_string()))
        }
    }

    /// What a bounded identity probe should report for a stub connection.
    #[derive(Clone, Copy, PartialEq)]
    enum ProbeOutcome {
        Respond,
        Timeout,
        Dead,
    }

    /// Stub whose bounded probe outcome can be switched at runtime, simulating
    /// an instance that is busy (timeout), dead (connection lost) or recovered.
    struct LivenessClient {
        target: String,
        outcome: Arc<std::sync::Mutex<ProbeOutcome>>,
    }

    impl LivenessClient {
        fn new(target: &str, outcome: ProbeOutcome) -> Self {
            Self {
                target: target.to_string(),
                outcome: Arc::new(std::sync::Mutex::new(outcome)),
            }
        }
    }

    #[async_trait]
    impl NeovimClientTrait for LivenessClient {
        fn target(&self) -> Option<String> {
            Some(self.target.clone())
        }

        fn is_alive(&self) -> bool {
            true
        }

        async fn disconnect(&self) -> Result<String, NeovimError> {
            Ok("disconnected".to_string())
        }

        async fn get_buffers(&self) -> Result<Vec<BufferInfo>, NeovimError> {
            Ok(Vec::new())
        }

        async fn execute_lua(&self, _code: &str) -> Result<Value, NeovimError> {
            Ok(Value::Nil)
        }

        async fn execute_lua_with_args(
            &self,
            _code: &str,
            _args: Vec<Value>,
        ) -> Result<Value, NeovimError> {
            Ok(Value::Nil)
        }

        async fn execute_lua_bounded(
            &self,
            _code: &str,
            _args: Vec<Value>,
            _timeout: std::time::Duration,
        ) -> Result<Value, NeovimError> {
            match *self.outcome.lock().unwrap() {
                ProbeOutcome::Respond => Ok(Value::String(
                    r#"{"pid":4242,"cwd":"/x","servername":"sock","version":"0.10.0"}"#.into(),
                )),
                ProbeOutcome::Timeout => Err(NeovimError::Timeout("busy".to_string())),
                ProbeOutcome::Dead => Err(NeovimError::Connection("dead".to_string())),
            }
        }

        async fn wait_for_notification(
            &self,
            notification_name: &str,
            _timeout_ms: u64,
        ) -> Result<Notification, NeovimError> {
            Ok(Notification {
                name: notification_name.to_string(),
                args: Vec::new(),
                timestamp: std::time::SystemTime::now(),
            })
        }

        async fn navigate(
            &self,
            _document: DocumentIdentifier,
            _position: Position,
        ) -> Result<NavigateResult, NeovimError> {
            Ok(NavigateResult {
                path: self.target.clone(),
                line: 0,
                column: 0,
                buffer_id: None,
                window_id: None,
                focus_preserved: None,
                reused_window: None,
                created_window: None,
                centered: None,
            })
        }

        async fn read_document(
            &self,
            _document: DocumentIdentifier,
            _start: i64,
            _end: i64,
        ) -> Result<String, NeovimError> {
            Ok(String::new())
        }
    }

    #[test]
    fn test_identity_scope_for_maps_target_kind_to_scope() {
        assert_eq!(identity_scope_for("127.0.0.1:6666"), IdentityScope::Remote);
        assert_eq!(identity_scope_for("[::1]:6666"), IdentityScope::Remote);
        assert_eq!(identity_scope_for("/tmp/nvim.sock"), IdentityScope::Local);
    }

    #[tokio::test]
    async fn test_refresh_liveness_prunes_confirmed_dead_connection() {
        let server = NeovimMcpServer::new();
        server.install_client(
            "dead-conn",
            Arc::new(LivenessClient::new("/tmp/dead.sock", ProbeOutcome::Dead)),
        );

        let statuses = server.refresh_connection_liveness().await;

        assert!(
            statuses.is_empty(),
            "confirmed-dead connection must be pruned, not listed"
        );
        assert!(server.connection_snapshot("dead-conn").is_none());
    }

    #[tokio::test]
    async fn test_refresh_liveness_marks_timeout_unresponsive_and_keeps_id() {
        let server = NeovimMcpServer::new();
        server.install_client(
            "busy-conn",
            Arc::new(LivenessClient::new("/tmp/busy.sock", ProbeOutcome::Timeout)),
        );

        let statuses = server.refresh_connection_liveness().await;

        assert_eq!(statuses.len(), 1);
        assert_eq!(statuses[0].connection_id, "busy-conn");
        assert_eq!(statuses[0].state, ConnectionState::Unresponsive);
        let snap = server
            .connection_snapshot("busy-conn")
            .expect("kept, not pruned");
        assert_eq!(snap.state, ConnectionState::Unresponsive);
        assert_eq!(snap.generation, 1);
    }

    #[tokio::test]
    async fn test_refresh_liveness_recovers_same_id_after_timeout() {
        let server = NeovimMcpServer::new();
        let outcome = Arc::new(std::sync::Mutex::new(ProbeOutcome::Timeout));
        let client = LivenessClient {
            target: "/tmp/busy.sock".to_string(),
            outcome: Arc::clone(&outcome),
        };
        server.install_client("busy-conn", Arc::new(client));

        let statuses = server.refresh_connection_liveness().await;
        assert_eq!(statuses[0].state, ConnectionState::Unresponsive);

        *outcome.lock().unwrap() = ProbeOutcome::Respond;
        let statuses = server.refresh_connection_liveness().await;

        assert_eq!(statuses.len(), 1);
        assert_eq!(statuses[0].connection_id, "busy-conn");
        assert_eq!(statuses[0].state, ConnectionState::Active);
        let snap = server
            .connection_snapshot("busy-conn")
            .expect("same ID survives");
        assert_eq!(snap.generation, 1);
        let identity = snap.identity.expect("identity refreshed on recovery");
        assert_eq!(identity.pid, Some(4242));
        assert_eq!(identity.cwd.as_deref(), Some("/x"));
    }

    #[test]
    fn test_http_session_starts_without_shared_connections() {
        let server = NeovimMcpServer::with_connect_mode(Some("auto".to_string()));
        server.install_client(
            "abc1234",
            Arc::new(StubClient {
                target: "/tmp/project.sock".to_string(),
            }),
        );

        let session_server = server.server_for_http_session();

        assert_eq!(session_server.connect_mode.as_deref(), Some("auto"));
        assert!(
            session_server.nvim_clients.is_empty(),
            "a session must not share the template's connection registry"
        );
        assert!(
            session_server.get_connection("abc1234").is_err(),
            "manual bindings must not leak into a new session"
        );
        let startup = session_server.startup.as_ref().expect("startup captured");
        assert_eq!(startup.targets.len(), 1);
        assert_eq!(startup.targets[0].target, "/tmp/project.sock");
    }

    #[test]
    fn test_http_stale_connection_is_pruned_from_registry() {
        let server = NeovimMcpServer::with_connect_mode(Some("manual".to_string()));
        let dead_connection_id = "dead123";

        // Insert a dead connection
        server.install_client(
            dead_connection_id,
            Arc::new(DeadStubClient {
                target: "/tmp/dead.sock".to_string(),
            }),
        );

        // Verify the connection exists in the registry
        assert!(server.nvim_clients.contains_key(dead_connection_id));

        // Try to get the connection - this should detect it's stale and prune it
        let result = server.get_connection(dead_connection_id);

        // Should return an error
        assert!(result.is_err(), "Expected error for stale connection");

        // Verify the error message contains expected information
        let error_message = match result {
            Err(e) => e.to_string(),
            Ok(_) => panic!("Expected error but got Ok"),
        };
        assert!(
            error_message.contains("no longer active") || error_message.contains("stale"),
            "Error should indicate connection is stale: {}",
            error_message
        );

        // Verify the dead connection was pruned from registry
        assert!(
            !server.nvim_clients.contains_key(dead_connection_id),
            "Dead connection should have been pruned from registry"
        );
    }

    #[cfg(unix)]
    #[test]
    fn test_find_targets_for_current_project_filters_stale_sockets() {
        use std::os::unix::net::UnixListener;

        let temp = short_tempdir();
        let escaped_project_root = escape_path(&get_current_project_root());
        let other_root = format!("{escaped_project_root}.other");
        let live_socket = temp
            .path()
            .join(format!(
                "nvim-mcp.{escaped_project_root}.{}.sock",
                next_test_pid()
            ))
            .to_string_lossy()
            .into_owned();
        let stale_socket = temp
            .path()
            .join(format!(
                "nvim-mcp.{escaped_project_root}.{}.sock",
                next_test_pid()
            ))
            .to_string_lossy()
            .into_owned();
        let other_project_socket = temp
            .path()
            .join(format!("nvim-mcp.{other_root}.{}.sock", next_test_pid()))
            .to_string_lossy()
            .into_owned();
        let regular_file = temp
            .path()
            .join(format!(
                "nvim-mcp.{escaped_project_root}.{}.sock",
                next_test_pid()
            ))
            .to_string_lossy()
            .into_owned();
        let symlink_socket = temp
            .path()
            .join(format!(
                "nvim-mcp.{escaped_project_root}.{}.sock",
                next_test_pid()
            ))
            .to_string_lossy()
            .into_owned();

        let live_listener =
            UnixListener::bind(&live_socket).expect("Should create live test socket");
        let stale_listener =
            UnixListener::bind(&stale_socket).expect("Should create stale test socket");
        drop(stale_listener);
        let other_listener =
            UnixListener::bind(&other_project_socket).expect("Should create other project socket");
        std::fs::write(&regular_file, "not a socket").expect("regular file fixture");
        std::os::unix::fs::symlink(&live_socket, &symlink_socket).expect("symlink fixture");

        let found = find_targets_for_current_project_in(temp.path());

        assert!(
            found.contains(&live_socket),
            "Live socket of the current project should be discoverable"
        );
        assert!(
            !found.contains(&stale_socket),
            "Stale socket should be filtered out"
        );
        assert!(
            !found.contains(&other_project_socket),
            "Other project's socket must not match the current project"
        );
        assert!(
            !found.contains(&regular_file),
            "Regular files are not candidates"
        );
        assert!(
            !found.contains(&symlink_socket),
            "Symlinks are not trusted candidates"
        );
        for path in [
            &live_socket,
            &stale_socket,
            &other_project_socket,
            &regular_file,
            &symlink_socket,
        ] {
            assert!(
                Path::new(path).symlink_metadata().is_ok(),
                "Discovery must not delete candidate path {path}"
            );
        }

        // The TempDir fixture removes the sockets and files when dropped.
        drop(live_listener);
        drop(other_listener);
    }

    #[cfg(unix)]
    #[test]
    fn test_find_targets_for_current_project_matches_exact_root_only() {
        use std::os::unix::net::UnixListener;

        let temp = short_tempdir();
        let escaped_project_root = escape_path(&get_current_project_root());
        let pid_a = next_test_pid();
        let pid_b = next_test_pid();

        // A second project whose escaped root is a suffix/extension of the
        // current project's root must not be picked up.
        let other_root = format!("{escaped_project_root}.other");
        let exact_a = temp
            .path()
            .join(format!("nvim-mcp.{escaped_project_root}.{pid_a}.sock"))
            .to_string_lossy()
            .into_owned();
        let exact_b = temp
            .path()
            .join(format!("nvim-mcp.{escaped_project_root}.{pid_b}.sock"))
            .to_string_lossy()
            .into_owned();
        let other = temp
            .path()
            .join(format!("nvim-mcp.{other_root}.{pid_a}.sock"))
            .to_string_lossy()
            .into_owned();

        let listener_a = UnixListener::bind(&exact_a).expect("bind exact a");
        let listener_b = UnixListener::bind(&exact_b).expect("bind exact b");
        let listener_other = UnixListener::bind(&other).expect("bind other");

        let mut found = find_targets_for_current_project_in(temp.path());
        found.sort();

        assert!(
            found.contains(&exact_a),
            "same-root socket for PID a should be discovered"
        );
        assert!(
            found.contains(&exact_b),
            "same-root socket for PID b should be discovered"
        );
        assert!(
            !found.contains(&other),
            "extended root '{other_root}' must not match '{escaped_project_root}'"
        );

        drop(listener_a);
        drop(listener_b);
        drop(listener_other);
    }

    #[cfg(unix)]
    #[test]
    fn test_find_get_all_targets_never_deletes_candidate_paths() {
        use std::os::unix::net::UnixListener;

        let plugin = short_tempdir();
        let runtime = short_tempdir();
        let live_socket = plugin.path().join("nvim-mcp.project.1.sock");
        let other_project_socket = plugin.path().join("nvim-mcp.other.2.sock");
        let stale_socket = plugin.path().join("nvim-mcp.project.3.sock");
        let regular_file = plugin.path().join("nvim-mcp.project.4.sock");
        let symlink_socket = plugin.path().join("nvim-mcp.project.5.sock");
        let native_socket = runtime.path().join("nvim.42.0");

        let live_listener = UnixListener::bind(&live_socket).expect("bind live");
        let other_listener = UnixListener::bind(&other_project_socket).expect("bind other");
        let stale_listener = UnixListener::bind(&stale_socket).expect("bind stale");
        drop(stale_listener);
        std::fs::write(&regular_file, "not a socket").expect("regular file");
        std::os::unix::fs::symlink(&live_socket, &symlink_socket).expect("symlink");
        let native_listener = UnixListener::bind(&native_socket).expect("bind native");

        let options = DiscoveryOptions {
            plugin_dirs: Some(vec![plugin.path().to_path_buf()]),
            runtime_dirs: Some(vec![runtime.path().to_path_buf()]),
            ..Default::default()
        };
        let found = live_targets_from(&options);

        let live_str = live_socket.to_string_lossy().into_owned();
        let other_str = other_project_socket.to_string_lossy().into_owned();
        let native_str = native_socket.to_string_lossy().into_owned();
        let regular_str = regular_file.to_string_lossy().into_owned();
        let stale_str = stale_socket.to_string_lossy().into_owned();
        let symlink_str = symlink_socket.to_string_lossy().into_owned();
        assert!(found.contains(&live_str), "live plugin socket is listed");
        assert!(
            found.contains(&other_str),
            "global listing includes other projects"
        );
        // Native runtime enumeration depends on confirming the owner uid,
        // which is unavailable in some unprivileged test environments.
        let _ = native_str;
        assert!(!found.contains(&regular_str), "regular file is skipped");
        assert!(!found.contains(&stale_str), "closed socket is skipped");
        assert!(!found.contains(&symlink_str), "symlink is skipped");

        for path in [
            &live_socket,
            &other_project_socket,
            &stale_socket,
            &regular_file,
            &symlink_socket,
            &native_socket,
        ] {
            assert!(
                std::fs::symlink_metadata(path).is_ok(),
                "Global enumeration must not delete {}",
                path.display()
            );
        }

        drop(live_listener);
        drop(other_listener);
        drop(native_listener);
    }

    #[cfg(unix)]
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn test_auto_connect_current_project_targets_skips_stale_sockets()
    -> Result<(), Box<dyn std::error::Error>> {
        use std::os::unix::net::UnixListener;

        // Isolate discovery from the developer's real plugin and runtime
        // sockets by pointing both seams at private directories.
        let temp = tempfile::tempdir()?;
        let live_pid = next_test_pid();
        let stale_pid = next_test_pid();
        let other_pid = next_test_pid();
        let live_socket = temp
            .path()
            .join(format!("nvim-mcp.isolated.{live_pid}.sock"))
            .to_string_lossy()
            .into_owned();
        let stale_socket = temp
            .path()
            .join(format!("nvim-mcp.isolated.{stale_pid}.sock"))
            .to_string_lossy()
            .into_owned();
        let other_project_socket = temp
            .path()
            .join(format!("nvim-mcp.other.{other_pid}.sock"))
            .to_string_lossy()
            .into_owned();
        let regular_file = temp
            .path()
            .join(format!("nvim-mcp.isolated.{}.sock", next_test_pid()))
            .to_string_lossy()
            .into_owned();
        let symlink_socket = temp
            .path()
            .join(format!("nvim-mcp.isolated.{}.sock", next_test_pid()))
            .to_string_lossy()
            .into_owned();

        let stale_listener =
            UnixListener::bind(&stale_socket).expect("Should create stale test socket");
        drop(stale_listener);
        std::fs::write(&regular_file, "not a socket")?;

        let nvim_guard = crate::test_utils::setup_test_neovim_instance(&live_socket).await?;
        std::os::unix::fs::symlink(&live_socket, &symlink_socket)?;

        // A live Neovim rooted in another project must not be auto-connected.
        let other_project = tempfile::tempdir()?;
        let other_child = std::process::Command::new(crate::test_utils::nvim_path())
            .args([
                "--headless",
                "-n",
                "-i",
                "NONE",
                "-u",
                "NONE",
                "--listen",
                &other_project_socket,
            ])
            .current_dir(other_project.path())
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()?;
        let other_guard =
            crate::test_utils::NeovimIpcGuard::new(other_child, other_project_socket.clone());
        let start = std::time::Instant::now();
        while std::os::unix::net::UnixStream::connect(&other_project_socket).is_err() {
            if start.elapsed() > Duration::from_secs(10) {
                return Err("other-project nvim did not listen".into());
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }

        let server = NeovimMcpServer::with_connect_mode(Some("auto".to_string()));

        auto_connect_project_with(
            &server,
            &DiscoveryOptions {
                project_root: Some(get_current_project_root()),
                plugin_dirs: Some(vec![temp.path().to_path_buf()]),
                runtime_dirs: Some(Vec::new()),
                ..Default::default()
            },
        )
        .await
        .expect("Auto-connect should still succeed with non-matching candidates present");

        let connected_targets: Vec<_> = server
            .nvim_clients
            .iter()
            .filter_map(|entry| {
                entry
                    .value()
                    .target
                    .clone()
                    .or_else(|| entry.value().client.target())
            })
            .filter(|target| {
                target.ends_with(&format!(".{live_pid}.sock"))
                    || target.ends_with(&format!(".{stale_pid}.sock"))
                    || target.ends_with(&format!(".{other_pid}.sock"))
            })
            .collect();

        assert!(
            connected_targets.contains(&live_socket),
            "Live socket of the current project should be auto-connected"
        );
        assert!(
            !connected_targets.contains(&stale_socket),
            "Stale socket should not be auto-connected"
        );
        assert!(
            !connected_targets.contains(&other_project_socket),
            "Another project's live instance must not be auto-connected"
        );
        for path in [
            &live_socket,
            &stale_socket,
            &other_project_socket,
            &regular_file,
            &symlink_socket,
        ] {
            assert!(
                std::fs::symlink_metadata(path).is_ok(),
                "Auto-connect discovery must not delete candidate path {path}"
            );
        }

        drop(other_guard);
        drop(nvim_guard);
        drop(other_project);
        Ok(())
    }

    #[tokio::test]
    async fn test_get_connection_prunes_stale_connections() -> Result<(), Box<dyn std::error::Error>>
    {
        // Create a stub client that simulates a dead connection
        struct DeadConnection {
            target_str: String,
        }

        #[async_trait]
        impl NeovimClientTrait for DeadConnection {
            fn target(&self) -> Option<String> {
                Some(self.target_str.clone())
            }

            fn is_alive(&self) -> bool {
                false // Simulate dead connection
            }

            async fn disconnect(&self) -> Result<String, NeovimError> {
                Ok(self.target_str.clone())
            }

            async fn get_buffers(&self) -> Result<Vec<BufferInfo>, NeovimError> {
                Err(NeovimError::Connection("Connection dead".to_string()))
            }

            async fn execute_lua(&self, _code: &str) -> Result<Value, NeovimError> {
                Err(NeovimError::Connection("Connection dead".to_string()))
            }

            async fn execute_lua_with_args(
                &self,
                _code: &str,
                _args: Vec<Value>,
            ) -> Result<Value, NeovimError> {
                Err(NeovimError::Connection("Connection dead".to_string()))
            }

            async fn execute_lua_bounded(
                &self,
                _code: &str,
                _args: Vec<Value>,
                _timeout: std::time::Duration,
            ) -> Result<Value, NeovimError> {
                Err(NeovimError::Connection("Connection dead".to_string()))
            }

            async fn wait_for_notification(
                &self,
                _notification_name: &str,
                _timeout_ms: u64,
            ) -> Result<Notification, NeovimError> {
                Err(NeovimError::Connection("Connection dead".to_string()))
            }

            async fn navigate(
                &self,
                _document: DocumentIdentifier,
                _position: Position,
            ) -> Result<NavigateResult, NeovimError> {
                Err(NeovimError::Connection("Connection dead".to_string()))
            }

            async fn read_document(
                &self,
                _document: DocumentIdentifier,
                _start: i64,
                _end: i64,
            ) -> Result<String, NeovimError> {
                Err(NeovimError::Connection("Connection dead".to_string()))
            }
        }

        let server = NeovimMcpServer::new();
        let connection_id = "test-dead-conn";

        // Insert a dead connection
        server.install_client(
            connection_id,
            Arc::new(DeadConnection {
                target_str: "/tmp/dead.sock".to_string(),
            }),
        );

        // Try to get the connection - it should be pruned and return an error
        let result = server.get_connection(connection_id);

        // Should fail with stale connection error
        assert!(result.is_err(), "Should return error for stale connection");

        // Verify the connection was removed from the registry
        assert!(
            server.nvim_clients.get(connection_id).is_none(),
            "Dead connection should be removed from registry"
        );

        Ok(())
    }
    #[test]
    fn test_connection_record_is_replaced_atomically_and_removed_by_generation() {
        let server = NeovimMcpServer::new();
        let first = server.install_client(
            "conn",
            Arc::new(StubClient {
                target: "/tmp/first.sock".to_string(),
            }),
        );
        assert_eq!(first, 1);
        let second = server.install_client(
            "conn",
            Arc::new(StubClient {
                target: "/tmp/second.sock".to_string(),
            }),
        );
        assert_eq!(second, 2);
        assert_eq!(server.connection_generation("conn"), Some(2));
        assert!(server.remove_connection_if("conn", first).is_none());
        let record = server.nvim_clients.get("conn").unwrap().value().clone();
        assert_eq!(record.generation, 2);
        assert_eq!(record.target.as_deref(), Some("/tmp/second.sock"));
        assert_eq!(record.client.target().as_deref(), Some("/tmp/second.sock"));
        assert!(server.remove_connection_if("conn", second).is_some());
        assert!(server.connection_generation("conn").is_none());
    }

    #[test]
    fn test_disconnect_detaches_only_this_session_traces() {
        use crate::server::debug::session::{ConnectionRef, TraceHandle, TraceState};

        let server = NeovimMcpServer::new();
        let other = server.server_for_http_session();
        let make_trace = |id: &str| TraceHandle {
            id: id.to_string(),
            connection: ConnectionRef {
                connection_id: "shared".to_string(),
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
        };
        server.debug_session.insert_trace(make_trace("t1"));
        other.debug_session.insert_trace(make_trace("t2"));
        assert_eq!(server.detach_traces("shared"), vec!["t1".to_string()]);
        assert_eq!(
            server.debug_session.trace("t1").unwrap().state,
            TraceState::Detached
        );
        assert_eq!(
            other.debug_session.trace("t2").unwrap().state,
            TraceState::Active
        );
        assert!(server.detach_traces("shared").is_empty());
    }

    fn test_identity(pid: u64, cwd: &str) -> InstanceIdentity {
        InstanceIdentity {
            scope: IdentityScope::Local,
            pid: Some(pid),
            cwd: Some(cwd.to_string()),
            servername: None,
            version: Some("0.10.0".to_string()),
        }
    }

    #[tokio::test]
    async fn test_manual_mode_does_not_auto_refresh_or_recover() {
        let server = NeovimMcpServer::with_connect_mode(Some("manual".to_string()));
        server.install_client_with_identity(
            "conn",
            Arc::new(LivenessClient::new("/tmp/x.sock", ProbeOutcome::Dead)),
            Some(test_identity(4242, "/p")),
        );

        server.refresh_auto_connections().await;

        let snap = server
            .connection_snapshot("conn")
            .expect("manual mode keeps its binding");
        assert_eq!(snap.generation, 1);
    }

    #[tokio::test]
    async fn test_auto_refresh_prunes_dead_binding_without_identity() {
        let server = NeovimMcpServer::with_connect_mode(Some("auto".to_string()));
        server.install_client(
            "conn",
            Arc::new(LivenessClient::new("/tmp/x.sock", ProbeOutcome::Dead)),
        );

        server.refresh_auto_connections().await;

        assert!(
            server.connection_snapshot("conn").is_none(),
            "without identity evidence the dead binding must be pruned"
        );
    }

    #[tokio::test]
    async fn test_auto_refresh_keeps_unresponsive_binding_and_recovers() {
        let server = NeovimMcpServer::with_connect_mode(Some("auto".to_string()));
        let outcome = Arc::new(std::sync::Mutex::new(ProbeOutcome::Timeout));
        let client = LivenessClient {
            target: "/tmp/busy.sock".to_string(),
            outcome: Arc::clone(&outcome),
        };
        server.install_client_with_identity(
            "conn",
            Arc::new(client),
            Some(test_identity(4242, "/x")),
        );

        server.refresh_auto_connections().await;
        let snap = server.connection_snapshot("conn").expect("kept while busy");
        assert_eq!(snap.state, ConnectionState::Unresponsive);
        assert_eq!(snap.generation, 1);

        // Fast-forward the round gate, then let the instance answer again.
        *outcome.lock().unwrap() = ProbeOutcome::Respond;
        server
            .auto_recovery
            .last_round_ms
            .store(0, Ordering::SeqCst);
        server.refresh_auto_connections().await;

        let snap = server
            .connection_snapshot("conn")
            .expect("same ID survives");
        assert_eq!(snap.state, ConnectionState::Active);
        assert_eq!(
            snap.generation, 1,
            "a timeout must never replace the binding"
        );
    }

    #[tokio::test]
    async fn test_reconnect_reports_already_active_for_a_live_binding() {
        let server = NeovimMcpServer::with_connect_mode(Some("manual".to_string()));
        server.install_client_with_identity(
            "conn",
            Arc::new(LivenessClient::new("/tmp/x.sock", ProbeOutcome::Respond)),
            Some(test_identity(4242, "/x")),
        );

        let report = server.reconnect_connection("conn").await.expect("active");

        assert_eq!(report["status"], "already_active");
        assert_eq!(report["generation"], 1);
        assert_eq!(server.connection_generation("conn"), Some(1));
    }

    #[tokio::test]
    async fn test_reconnect_keeps_the_binding_when_the_probe_times_out() {
        let server = NeovimMcpServer::with_connect_mode(Some("manual".to_string()));
        server.install_client_with_identity(
            "conn",
            Arc::new(LivenessClient::new("/tmp/x.sock", ProbeOutcome::Timeout)),
            Some(test_identity(4242, "/x")),
        );

        let err = server
            .reconnect_connection("conn")
            .await
            .expect_err("a timeout is not a replacement");
        assert_eq!(err.data.as_ref().unwrap()["error_type"], "unresponsive");
        let snap = server.connection_snapshot("conn").expect("binding kept");
        assert_eq!(snap.generation, 1);
    }

    #[tokio::test]
    async fn test_reconnect_refuses_a_binding_without_identity() {
        let server = NeovimMcpServer::with_connect_mode(Some("manual".to_string()));
        server.install_client(
            "conn",
            Arc::new(LivenessClient::new("/tmp/x.sock", ProbeOutcome::Dead)),
        );

        let err = server
            .reconnect_connection("conn")
            .await
            .expect_err("no identity means no safe recovery");
        assert_eq!(err.data.as_ref().unwrap()["error_type"], "unknown_identity");
        assert!(server.connection_snapshot("conn").is_some());
    }

    #[tokio::test]
    async fn test_recovery_never_revives_a_replaced_binding() {
        let server = NeovimMcpServer::with_connect_mode(Some("manual".to_string()));
        server.install_client_with_identity(
            "conn",
            Arc::new(LivenessClient::new("/tmp/old.sock", ProbeOutcome::Dead)),
            Some(test_identity(4242, "/x")),
        );
        let stale = server.connection_snapshot("conn").expect("snapshot");

        // A new binding replaced the old generation before recovery ran.
        server.install_client(
            "conn",
            Arc::new(StubClient {
                target: "/tmp/new.sock".to_string(),
            }),
        );

        let err = match server.recover_connection("conn", &stale).await {
            Ok(_) => panic!("a replaced binding must be left untouched"),
            Err(err) => err,
        };
        assert_eq!(err.data.as_ref().unwrap()["error_type"], "binding_changed");
        let snap = server
            .connection_snapshot("conn")
            .expect("new binding kept");
        assert_eq!(snap.generation, 2);
        assert_eq!(snap.target.as_deref(), Some("/tmp/new.sock"));
    }

    fn stale_record_fixture(target: &str, generation: u64) -> ConnectionRecord {
        ConnectionRecord {
            client: Arc::new(DeadStubClient {
                target: target.to_string(),
            }),
            target: Some(target.to_string()),
            generation,
            identity: Some(test_identity(4242, "/project")),
            state: ConnectionState::Active,
            last_probe_ms: None,
        }
    }

    #[test]
    fn test_removed_stale_connection_is_remembered_for_repeat_and_unknown_is_distinct() {
        let server = NeovimMcpServer::new();
        server.install_client(
            "dead-conn",
            Arc::new(DeadStubClient {
                target: "/tmp/dead.sock".to_string(),
            }),
        );

        let first = match server.get_connection("dead-conn") {
            Err(error) => error,
            Ok(_) => panic!("stale first access must fail"),
        };
        let first_data = first.data.as_ref().expect("stale error data");
        assert_eq!(first_data["error_type"], "stale_connection");
        assert_eq!(first_data["suggested_action"], "reconnect");
        assert_eq!(first_data["auto_retry"], false);
        assert_eq!(first_data["target"], "/tmp/dead.sock");
        assert_eq!(first_data["generation"], 1);
        assert!(server.nvim_clients.get("dead-conn").is_none());

        // A repeated lookup still reports the stale connection, not unknown.
        let second = match server.get_connection("dead-conn") {
            Err(error) => error,
            Ok(_) => panic!("stale repeat access must fail"),
        };
        let second_data = second.data.as_ref().expect("repeat stale error data");
        assert_eq!(second_data["error_type"], "stale_connection");
        assert_eq!(second_data["suggested_action"], "reconnect");
        assert_eq!(second_data["target"], "/tmp/dead.sock");
        assert!(second_data["stale_since_ms"].as_u64().is_some());
        assert!(second.to_string().contains("no longer active"));

        // An ID that was never connected is a different condition.
        let unknown = match server.get_connection("never-connected") {
            Err(error) => error,
            Ok(_) => panic!("unknown id must fail"),
        };
        assert!(unknown.to_string().contains("No Neovim connection found"));
        let unknown_data = unknown.data.as_ref().expect("unknown error data");
        assert_eq!(unknown_data["error_type"], "unknown_connection");
        assert!(unknown_data.get("suggested_action").is_none());

        // Explicit cleanup clears the hint.
        server.clear_recovery_state("dead-conn");
        let cleared = match server.get_connection("dead-conn") {
            Err(error) => error,
            Ok(_) => panic!("cleared stale id must fail"),
        };
        assert_eq!(
            cleared.data.as_ref().unwrap()["error_type"],
            "unknown_connection"
        );
    }

    #[tokio::test]
    async fn test_liveness_refresh_records_stale_before_repeat_access() {
        let server = NeovimMcpServer::new();
        server.install_client(
            "dead-conn",
            Arc::new(LivenessClient::new("/tmp/dead.sock", ProbeOutcome::Dead)),
        );

        let statuses = server.refresh_connection_liveness().await;
        assert!(statuses.is_empty());
        assert!(server.connection_snapshot("dead-conn").is_none());

        let error = match server.get_connection("dead-conn") {
            Err(error) => error,
            Ok(_) => panic!("stale after liveness cleanup must fail"),
        };
        let data = error
            .data
            .as_ref()
            .expect("stale data from liveness cleanup");
        assert_eq!(data["error_type"], "stale_connection");
        assert_eq!(data["suggested_action"], "reconnect");
        assert_eq!(data["target"], "/tmp/dead.sock");
    }

    #[test]
    fn test_stale_records_expire_and_are_bounded() {
        let server = NeovimMcpServer::new();
        let base = 1_000_000u64;
        server.record_stale_connection_at("old", &stale_record_fixture("/tmp/old.sock", 1), base);
        assert!(
            server
                .stale_connection_snapshot("old", base + STALE_CONNECTION_TTL_MS - 1)
                .is_some()
        );
        assert!(
            server
                .stale_connection_snapshot("old", base + STALE_CONNECTION_TTL_MS)
                .is_none(),
            "expired stale record must be reclaimed"
        );
        assert!(!server.stale_connections.contains_key("old"));

        for index in 0..MAX_STALE_CONNECTIONS {
            let target = format!("/tmp/stale-{index}.sock");
            server.record_stale_connection_at(
                &format!("id-{index}"),
                &stale_record_fixture(&target, 1),
                base + 100 + index as u64,
            );
        }
        assert_eq!(server.stale_connections.len(), MAX_STALE_CONNECTIONS);
        server.record_stale_connection_at(
            "newest",
            &stale_record_fixture("/tmp/newest.sock", 1),
            base + 100 + MAX_STALE_CONNECTIONS as u64,
        );
        assert_eq!(server.stale_connections.len(), MAX_STALE_CONNECTIONS);
        assert!(
            !server.stale_connections.contains_key("id-0"),
            "oldest stale record should be evicted at capacity"
        );
        assert!(server.stale_connections.contains_key("newest"));
    }

    #[test]
    fn test_stale_generation_prevents_old_callbacks_overwriting_new_binding() {
        let server = NeovimMcpServer::new();
        server.install_client_with_identity(
            "conn",
            Arc::new(DeadStubClient {
                target: "/tmp/old.sock".to_string(),
            }),
            Some(test_identity(1, "/old")),
        );
        assert!(server.get_connection("conn").is_err());
        assert!(
            server
                .stale_connection_snapshot("conn", now_millis())
                .is_some()
        );

        // A fresh binding for the same ID starts above the stale generation
        // and clears the stale hint.
        let generation = server.install_client_with_identity(
            "conn",
            Arc::new(StubClient {
                target: "/tmp/new.sock".to_string(),
            }),
            Some(test_identity(2, "/new")),
        );
        assert_eq!(generation, 2);
        assert!(
            server
                .stale_connection_snapshot("conn", now_millis())
                .is_none()
        );

        // Old-generation callbacks must not mutate the new record.
        server.update_identity_if("conn", 1, test_identity(99, "/stale"));
        server.mark_unresponsive("conn", 1);
        server.mark_probed_if("conn", 1, 123);
        assert!(server.remove_connection_if("conn", 1).is_none());
        let snapshot = server
            .connection_snapshot("conn")
            .expect("new binding kept");
        assert_eq!(snapshot.generation, 2);
        assert_eq!(snapshot.state, ConnectionState::Active);
        assert_eq!(snapshot.target.as_deref(), Some("/tmp/new.sock"));
        assert_eq!(snapshot.identity.unwrap().pid, Some(2));
    }

    #[tokio::test]
    async fn test_recover_stale_refuses_a_newer_generation() {
        let server = NeovimMcpServer::new();
        let now = now_millis();
        server.record_stale_connection_at("conn", &stale_record_fixture("/tmp/old.sock", 1), now);
        let stale = server
            .stale_connection_snapshot("conn", now)
            .expect("stale record");

        // A same-ID reconnect installed generation 2 before recovery ran.
        server.install_client(
            "conn",
            Arc::new(StubClient {
                target: "/tmp/new.sock".to_string(),
            }),
        );
        assert_eq!(server.connection_generation("conn"), Some(2));

        let error = match server.recover_stale_connection("conn", &stale).await {
            Err(error) => error,
            Ok(_) => panic!("stale recovery must not overwrite a newer binding"),
        };
        assert_eq!(
            error.data.as_ref().unwrap()["error_type"],
            "binding_changed"
        );
        let snapshot = server
            .connection_snapshot("conn")
            .expect("new binding kept");
        assert_eq!(snapshot.generation, 2);
        assert_eq!(snapshot.target.as_deref(), Some("/tmp/new.sock"));
    }

    #[tokio::test]
    async fn test_reconnect_stale_without_identity_is_rejected() {
        let server = NeovimMcpServer::new();
        let mut record = stale_record_fixture("/tmp/old.sock", 1);
        record.identity = None;
        server.record_stale_connection_at("conn", &record, now_millis());
        let error = match server.reconnect_connection("conn").await {
            Err(error) => error,
            Ok(_) => panic!("no identity means no safe stale recovery"),
        };
        assert_eq!(
            error.data.as_ref().unwrap()["error_type"],
            "unknown_identity"
        );
    }
}
