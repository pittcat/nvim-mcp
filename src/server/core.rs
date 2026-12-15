use std::process::Command;
use std::sync::Arc;

use dashmap::DashMap;
use rmcp::{ErrorData as McpError, RoleServer, service::RequestContext};
use tracing::{debug, info, warn};

use crate::{
    logging::{preview_text, request_context_id},
    neovim::{NeovimClientTrait, NeovimError},
    server::{
        debug::session::DebugSession,
        hybrid_router::{DynamicToolBox, HybridToolRouter},
        lua_tools,
    },
};

/// A Neovim client handle that can be cloned and held across await points
/// without borrowing the connection table.
pub type SharedNeovimClient = Arc<dyn NeovimClientTrait + Send + Sync>;

/// One connection record: the client, its target and its generation are
/// replaced together, so readers never see a mismatched pair.
#[derive(Clone)]
pub struct ConnectionRecord {
    pub client: SharedNeovimClient,
    pub target: Option<String>,
    pub generation: u64,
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

#[derive(Clone)]
pub struct NeovimMcpServer {
    pub nvim_clients: Arc<DashMap<String, ConnectionRecord>>,
    pub hybrid_router: HybridToolRouter,
    pub connect_mode: Option<String>,
    /// Debug records (traces, snapshots, sandboxes) private to this service
    /// session. Clones of the server share them; HTTP sessions get their own.
    pub debug_session: Arc<DebugSession>,
    /// Weak references to every session's debug records, so a shared
    /// connection disconnect can stop the traces of all sessions.
    debug_sessions: Arc<std::sync::Mutex<Vec<std::sync::Weak<DebugSession>>>>,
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
        let debug_sessions = Arc::new(std::sync::Mutex::new(Vec::new()));
        debug_sessions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(Arc::downgrade(&debug_session));
        Self {
            nvim_clients: Arc::new(DashMap::new()),
            hybrid_router: HybridToolRouter::new(static_router, static_tool_descriptions),
            connect_mode,
            debug_session,
            debug_sessions,
        }
    }

    fn register_debug_session(&self, session: &Arc<DebugSession>) {
        let mut sessions = self
            .debug_sessions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        sessions.retain(|weak| weak.strong_count() > 0);
        sessions.push(Arc::downgrade(session));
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
        let mut entry = self
            .nvim_clients
            .entry(connection_id.to_string())
            .or_insert_with(|| ConnectionRecord {
                client: Arc::clone(&client),
                target: None,
                generation: 0,
            });
        let generation = entry.generation.saturating_add(1);
        let target = client.target();
        *entry = ConnectionRecord {
            client,
            target,
            generation,
        };
        generation
    }

    /// Remove the record only when it is still the expected generation.
    pub fn remove_connection_if(
        &self,
        connection_id: &str,
        generation: u64,
    ) -> Option<ConnectionRecord> {
        self.nvim_clients
            .remove_if(connection_id, |_, record| record.generation == generation)
            .map(|(_, record)| record)
    }

    /// Detach the traces of a connection in every live session. Trace IDs are
    /// session-scoped, so the returned IDs can be stopped on the target.
    pub fn detach_traces_everywhere(&self, connection_id: &str) -> Vec<String> {
        let sessions: Vec<Arc<DebugSession>> = {
            let mut registry = self
                .debug_sessions
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            registry.retain(|weak| weak.strong_count() > 0);
            registry.iter().filter_map(|weak| weak.upgrade()).collect()
        };
        let mut ids = Vec::new();
        for session in sessions {
            ids.extend(session.detach_traces(connection_id));
        }
        ids
    }

    /// Clear detached traces on a client that is about to be disconnected.
    pub async fn stop_traces_on_client(&self, connection_id: &str, client: &dyn NeovimClientTrait) {
        for trace_id in self.detach_traces_everywhere(connection_id) {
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
        for _ in 0..2 {
            let Some(record) = self
                .nvim_clients
                .get(connection_id)
                .map(|entry| entry.value().clone())
            else {
                warn!(context_id = connection_id, "Connection not found");
                return Err(McpError::invalid_request(
                    format!("No Neovim connection found for ID: {connection_id}"),
                    None,
                ));
            };
            if record.client.is_alive() {
                debug!(
                    context_id = connection_id,
                    "Connection found: {}", connection_id
                );
                return Ok(record.client);
            }
            warn!(
                context_id = connection_id,
                "Stale connection detected, removing"
            );
            let target = record
                .target
                .clone()
                .or_else(|| record.client.target())
                .map(|t| preview_text(&t, 80))
                .unwrap_or_else(|| "Unknown".to_string());
            // Remove only the record we just inspected; a concurrent
            // reconnect may already have installed a newer generation.
            if self
                .remove_connection_if(connection_id, record.generation)
                .is_some()
            {
                self.detach_traces_everywhere(connection_id);
                return Err(McpError::invalid_request(
                    format!(
                        "Neovim connection for ID '{}' is no longer active (target: {}). Please reconnect using the connect tool.",
                        connection_id, target
                    ),
                    Some(serde_json::json!({
                        "connection_id": connection_id,
                        "target": target,
                        "error_type": "stale_connection",
                        "suggested_action": "reconnect"
                    })),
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
                "suggested_action": "reconnect"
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

    /// Server instance for a new HTTP session. Connections stay shared, while
    /// debug records are private to the new session.
    pub fn server_for_http_session(&self) -> Self {
        let mut server = self.clone();
        server.debug_session = DebugSession::new();
        self.register_debug_session(&server.debug_session);
        server
    }

    pub(crate) async fn setup_new_client(
        &self,
        connection_id: &String,
        client: SharedNeovimClient,
        ctx: &RequestContext<RoleServer>,
    ) -> Result<(), McpError> {
        let context_id = request_context_id(ctx, "setup_client");
        let mut should_notify = self.nvim_clients.is_empty();
        info!(context_id = %context_id, "Registering new client: {}", connection_id);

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

        self.install_client(connection_id, client);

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

/// Get platform-specific temp directory
fn get_temp_dir() -> String {
    if cfg!(target_os = "windows") {
        std::env::var("TEMP").unwrap_or_else(|_| "C:\\temp".to_string())
    } else {
        "/tmp".to_string()
    }
}

#[cfg(unix)]
fn is_live_socket_target(target: &str) -> bool {
    match std::os::unix::net::UnixStream::connect(target) {
        Ok(stream) => {
            drop(stream);
            true
        }
        Err(err) => {
            if matches!(
                err.kind(),
                std::io::ErrorKind::ConnectionRefused | std::io::ErrorKind::NotFound
            ) {
                match std::fs::remove_file(target) {
                    Ok(()) => info!("Removed stale Neovim socket target: {target}"),
                    Err(remove_err) if remove_err.kind() == std::io::ErrorKind::NotFound => {}
                    Err(remove_err) => {
                        warn!("Failed to remove stale Neovim socket {target}: {remove_err}")
                    }
                }
            } else {
                warn!("Skipping unreachable Neovim socket {target}: {err}");
            }

            false
        }
    }
}

#[cfg(not(unix))]
fn is_live_socket_target(_target: &str) -> bool {
    true
}

fn filter_live_socket_targets<I>(targets: I) -> Vec<String>
where
    I: IntoIterator<Item = String>,
{
    targets
        .into_iter()
        .filter(|target| is_live_socket_target(target))
        .collect()
}

/// Find all existing nvim-mcp socket targets in the filesystem
/// Returns a vector of socket paths that match the pattern generated by the Lua plugin
pub fn find_get_all_targets() -> Vec<String> {
    let temp_dir = get_temp_dir();
    let pattern = format!("{temp_dir}/nvim-mcp.*.sock");

    match glob::glob(&pattern) {
        Ok(paths) => filter_live_socket_targets(
            paths
                .filter_map(|entry| entry.ok())
                .map(|path| path.to_string_lossy().to_string()),
        ),
        Err(_) => Vec::new(),
    }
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
fn escape_path(path: &str) -> String {
    path.trim().replace("/", "%")
}

/// Split a plugin socket filename stem into its escaped project root and PID.
///
/// The plugin names sockets `nvim-mcp.<escaped_root>.<pid>.sock`. The PID is
/// the trailing all-digit component; the escaped root is everything before it
/// (and may itself contain dots and digits, e.g. `/a/b.c` → `%a%b.c`).
/// Returns `None` when the filename does not end in a numeric PID.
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
pub fn find_targets_for_current_project() -> Vec<String> {
    let current_project_root = get_current_project_root();
    let escaped_project_root = escape_path(&current_project_root);

    let temp_dir = get_temp_dir();
    let pattern = format!("{temp_dir}/nvim-mcp.*.sock");

    match glob::glob(&pattern) {
        Ok(paths) => filter_live_socket_targets(paths.filter_map(|entry| {
            let path = entry.ok()?;
            let file_name = path.file_name()?.to_str()?;
            socket_belongs_to_project(file_name, &escaped_project_root)
                .then(|| path.to_string_lossy().to_string())
        })),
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

    let old_client = server
        .nvim_clients
        .get(&connection_id)
        .map(|entry| entry.value().client.clone());
    if let Some(old_client) = old_client.as_ref()
        && let Some(existing_target) = old_client.target()
        && existing_target == target
        && old_client.is_alive()
    {
        debug!("Already connected to {target} with ID {connection_id}");
        return Ok(connection_id);
    }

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

    server.install_client(&connection_id, client);

    if let Some(old_client) = old_client {
        debug!("Disconnecting old connection for {target}");
        server
            .stop_traces_on_client(&connection_id, old_client.as_ref())
            .await;
        let _ = old_client.disconnect().await;
    }

    debug!("Successfully connected to {target} with ID {connection_id}");
    Ok(connection_id)
}

/// Auto-connect to all Neovim targets for the current project
/// Returns list of successful connection IDs, or list of failures
pub async fn auto_connect_current_project_targets(
    server: &NeovimMcpServer,
) -> Result<Vec<String>, Vec<(String, String)>> {
    let project_targets = find_targets_for_current_project();
    let current_project = get_current_project_root();

    if project_targets.is_empty() {
        info!("No Neovim instances found for current project: {current_project}");
        return Ok(Vec::new());
    }

    info!(
        "Found {} Neovim instances for current project: {current_project}",
        project_targets.len()
    );

    let mut successful_connections = Vec::new();
    let mut failed_connections = Vec::new();

    for target in project_targets {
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

    #[test]
    fn test_http_session_server_preserves_existing_connections() {
        let server = NeovimMcpServer::with_connect_mode(Some("auto".to_string()));
        server.install_client(
            "abc1234",
            Arc::new(StubClient {
                target: "/tmp/project.sock".to_string(),
            }),
        );

        let session_server = server.server_for_http_session();

        assert_eq!(session_server.connect_mode.as_deref(), Some("auto"));
        assert_eq!(session_server.nvim_clients.len(), 1);
        assert!(session_server.get_connection("abc1234").is_ok());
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

        let live_pid = next_test_pid();
        let stale_pid = next_test_pid();
        let escaped_project_root = escape_path(&get_current_project_root());
        let live_socket = format!("/tmp/nvim-mcp.{escaped_project_root}.{live_pid}.sock");
        let stale_socket = format!("/tmp/nvim-mcp.{escaped_project_root}.{stale_pid}.sock");

        let live_listener =
            UnixListener::bind(&live_socket).expect("Should create live test socket");
        let stale_listener =
            UnixListener::bind(&stale_socket).expect("Should create stale test socket");
        drop(stale_listener);

        let matching_targets: Vec<_> = find_targets_for_current_project()
            .into_iter()
            .filter(|target| {
                target.ends_with(&format!(".{live_pid}.sock"))
                    || target.ends_with(&format!(".{stale_pid}.sock"))
            })
            .collect();

        assert!(
            matching_targets.contains(&live_socket),
            "Live socket should remain discoverable"
        );
        assert!(
            !matching_targets.contains(&stale_socket),
            "Stale socket should be filtered out"
        );
        assert!(
            !Path::new(&stale_socket).exists(),
            "Stale socket file should be cleaned up"
        );

        drop(live_listener);
        let _ = std::fs::remove_file(&live_socket);
    }

    #[cfg(unix)]
    #[test]
    fn test_find_targets_for_current_project_matches_exact_root_only() {
        use std::os::unix::net::UnixListener;

        let escaped_project_root = escape_path(&get_current_project_root());
        let pid_a = next_test_pid();
        let pid_b = next_test_pid();

        // A second project whose escaped root is a suffix/extension of the
        // current project's root must not be picked up.
        let other_root = format!("{escaped_project_root}.other");
        let exact_a = format!("/tmp/nvim-mcp.{escaped_project_root}.{pid_a}.sock");
        let exact_b = format!("/tmp/nvim-mcp.{escaped_project_root}.{pid_b}.sock");
        let other = format!("/tmp/nvim-mcp.{other_root}.{pid_a}.sock");

        let listener_a = UnixListener::bind(&exact_a).expect("bind exact a");
        let listener_b = UnixListener::bind(&exact_b).expect("bind exact b");
        let listener_other = UnixListener::bind(&other).expect("bind other");

        let mut found: Vec<_> = find_targets_for_current_project()
            .into_iter()
            .filter(|target| {
                target.ends_with(&format!(".{pid_a}.sock"))
                    || target.ends_with(&format!(".{pid_b}.sock"))
            })
            .collect();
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
        let _ = std::fs::remove_file(&exact_a);
        let _ = std::fs::remove_file(&exact_b);
        let _ = std::fs::remove_file(&other);
    }

    #[cfg(unix)]
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn test_auto_connect_current_project_targets_skips_stale_sockets()
    -> Result<(), Box<dyn std::error::Error>> {
        use std::os::unix::net::UnixListener;

        let _lock = crate::test_utils::NEOVIM_TEST_MUTEX.lock().unwrap();

        let live_pid = next_test_pid();
        let stale_pid = next_test_pid();
        let escaped_project_root = escape_path(&get_current_project_root());
        let live_socket = format!("/tmp/nvim-mcp.{escaped_project_root}.{live_pid}.sock");
        let stale_socket = format!("/tmp/nvim-mcp.{escaped_project_root}.{stale_pid}.sock");

        let stale_listener =
            UnixListener::bind(&stale_socket).expect("Should create stale test socket");
        drop(stale_listener);

        let nvim_guard = crate::test_utils::setup_test_neovim_instance(&live_socket).await?;
        let server = NeovimMcpServer::with_connect_mode(Some("auto".to_string()));

        auto_connect_current_project_targets(&server)
            .await
            .expect("Auto-connect should still succeed with a stale socket present");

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
            })
            .collect();

        assert!(
            connected_targets.contains(&live_socket),
            "Live socket should be auto-connected"
        );
        assert!(
            !connected_targets.contains(&stale_socket),
            "Stale socket should not be auto-connected"
        );
        assert!(
            !Path::new(&stale_socket).exists(),
            "Stale socket should be removed during auto-discovery"
        );

        drop(nvim_guard);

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
    fn test_disconnect_detaches_traces_in_every_live_session() {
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
        let mut detached = server.detach_traces_everywhere("shared");
        detached.sort();
        assert_eq!(detached, vec!["t1".to_string(), "t2".to_string()]);
        assert_eq!(
            server.debug_session.trace("t1").unwrap().state,
            TraceState::Detached
        );
        assert_eq!(
            other.debug_session.trace("t2").unwrap().state,
            TraceState::Detached
        );
        assert!(server.detach_traces_everywhere("shared").is_empty());
    }
}
