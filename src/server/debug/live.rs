//! Authorized live UI access to a working Neovim instance (KTD1, KTD5, R6, R7).
//!
//! A live grant is created only after a local confirmation prompt on the
//! target binds a one-time challenge to the MCP session, target identity,
//! connection generation and expiry. All observations and input travel over a
//! dedicated RPC channel and UI attachment; the working instance's process,
//! buffers and original UI are never closed or resized.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant};

use rmcp::{ErrorData as McpError, model::CallToolResult};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::Mutex as AsyncMutex;
use tokio::time::timeout;

use crate::neovim::client::{Connection, NeovimClient, NeovimClientTrait};
use crate::neovim::ui::UiRuntime;
use crate::neovim::ui::history::{MAX_TEXT_BYTES, WaitCondition, WaitEvent, parse_condition};
use crate::server::core::{
    NeovimMcpServer, SharedNeovimClient, TargetKind, classify_target, identity_scope_for,
};
use crate::server::lua_tools::convert_nvim_value_to_json;

use super::replay::KeyInputMode;
use super::{envelope, now_rfc3339, tool_result};

/// Default live grant lifetime (5 minutes, no implicit renewal).
pub const DEFAULT_LIVE_TTL_MS: u64 = 5 * 60 * 1000;
/// Maximum live grant lifetime.
pub const MAX_LIVE_TTL_MS: u64 = 24 * 60 * 60 * 1000;
/// Default wait for the local confirmation prompt.
pub const DEFAULT_APPROVAL_TIMEOUT_MS: u64 = 30_000;
/// Maximum wait for the local confirmation prompt.
pub const MAX_APPROVAL_TIMEOUT_MS: u64 = 120_000;
/// Maximum wait for the dedicated UI to publish its first frame.
pub const ATTACH_TIMEOUT: Duration = Duration::from_secs(5);

const PLUGIN_CALL_LUA: &str = r#"
local params = vim.json.decode(...)
local unpack_args = table.unpack or unpack
local ok, mod = pcall(require, "nvim-mcp.ui")
if not ok then
    return { error = { code = "plugin_missing", message = tostring(mod) } }
end
local method = params.method
if type(mod[method]) ~= "function" then
    return { error = { code = "plugin_method_missing", message = tostring(method) } }
end
local args = params.args or {}
local ok_call, result = pcall(function()
    if #args == 0 then
        return mod[method]()
    elseif #args == 1 then
        return mod[method](args[1])
    else
        return mod[method](unpack_args(args))
    end
end)
if not ok_call then
    return { error = { code = "plugin_call_failed", message = tostring(result) } }
end
return { data = result }
"#;

const EXISTING_UI_SIZE_LUA: &str = r#"
local uis = vim.api.nvim_list_uis()
local ui = uis[1]
local width = (ui and (ui.width or ui.cols)) or vim.o.columns
local height = (ui and (ui.height or ui.rows)) or vim.o.lines
return vim.json.encode({ cols = width, rows = height, ui_count = #uis })
"#;

const LIVE_KEYS_LUA: &str = r#"
local params = vim.json.decode(...)
local mode = params.mode or "input"
local keys = params.keys or ""
if keys == "" then
    return { error = { code = "invalid_keys", message = "keys must not be empty" } }
end
if mode == "input" then
    local ok, err = pcall(vim.api.nvim_input, keys)
    if not ok then
        return { error = { code = "invalid_keys", message = tostring(err) } }
    end
    vim.wait(0)
    return { data = { mode = "input", keys = keys, sent = keys } }
elseif mode == "normal" then
    local termcodes = vim.api.nvim_replace_termcodes(keys, true, false, true)
    local ok, err = pcall(vim.cmd, "normal! " .. termcodes)
    if not ok then
        return { error = { code = "invalid_keys", message = tostring(err) } }
    end
    vim.wait(0)
    return { data = { mode = "normal", keys = keys, sent = keys } }
elseif mode == "insert" then
    local escaped = keys:gsub("<", "<lt>")
    local seq = "i" .. escaped .. "<Esc>"
    local ok, err = pcall(vim.api.nvim_input, seq)
    if not ok then
        return { error = { code = "invalid_keys", message = tostring(err) } }
    end
    vim.wait(0)
    return { data = { mode = "insert", keys = keys, sent = seq } }
end
return { error = { code = "invalid_keys", message = "unknown key mode: " .. tostring(mode) } }
"#;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum LivePermission {
    #[serde(alias = "read", alias = "watch")]
    Observe,
    #[serde(alias = "write", alias = "keys")]
    Input,
}

impl LivePermission {
    pub fn as_str(self) -> &'static str {
        match self {
            LivePermission::Observe => "observe",
            LivePermission::Input => "input",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum LiveUiAction {
    #[serde(alias = "grant")]
    Request,
    Attach,
    Observe,
    Wait,
    Diff,
    Assert,
    Input,
    Detach,
    Revoke,
    List,
}

#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
pub struct LiveUiRequest {
    pub action: LiveUiAction,
    /// Connection to authorize; required when more than one instance matches.
    pub connection_id: Option<String>,
    /// Explicit target address (socket path or TCP address); ambiguous targets are refused.
    pub target: Option<String>,
    /// Authorization handle returned by `request`.
    pub handle_id: Option<String>,
    /// Permissions requested: `observe` and/or `input` (default observe).
    #[serde(alias = "permission")]
    pub permissions: Option<Vec<LivePermission>>,
    /// Convenience flag for the observe permission.
    pub observe: Option<bool>,
    /// Convenience flag for the input permission.
    pub input: Option<bool>,
    /// Grant lifetime in milliseconds (default 300000, no implicit renewal).
    pub ttl_ms: Option<u64>,
    /// Time allowed for the local confirmation prompt (default 30000).
    #[serde(default, alias = "confirm_timeout_ms")]
    pub approval_timeout_ms: Option<u64>,
    /// Keys for `input`.
    pub keys: Option<String>,
    /// Key input mode: input (default), normal or insert.
    pub mode: Option<KeyInputMode>,
    /// Explicit frame reference for observe/diff/assert.
    pub frame_id: Option<String>,
    pub cursor: Option<usize>,
    pub limit: Option<usize>,
    pub max_bytes: Option<usize>,
    /// Wait condition: text_present, text_absent, next_refresh, changed, idle.
    pub condition: Option<String>,
    pub text: Option<String>,
    pub since: Option<String>,
    pub timeout_ms: Option<u64>,
    pub idle_ms: Option<u64>,
    /// Diff base frame (target defaults to the latest frame).
    #[serde(default, alias = "base_frame", alias = "base_frame_id")]
    pub base: Option<String>,
    #[serde(
        default,
        alias = "target_frame",
        alias = "target_frame_id",
        alias = "other_frame_id"
    )]
    pub target_frame: Option<String>,
    /// Assertion path/operator/expected value.
    pub path: Option<String>,
    pub op: Option<super::replay::AssertOp>,
    #[serde(default, alias = "expected")]
    pub value: Option<Value>,
    pub line: Option<usize>,
    pub col: Option<usize>,
    pub cursor_row: Option<u16>,
    pub cursor_col: Option<u16>,
    pub float_path: Option<String>,
    pub float_visible: Option<bool>,
    #[serde(default, alias = "win")]
    pub window: Option<i64>,
    pub count: Option<usize>,
    pub relative: Option<String>,
    pub anchor: Option<String>,
    pub row: Option<Value>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub border: Option<Value>,
    pub message: Option<String>,
    /// Read-only probe to evaluate on the same observation (for example complete).
    pub query: Option<super::replay::QuerySpec>,
}

/// A dedicated RPC channel to the target, kept separate from the normal
/// connection used for navigation/subscriptions/diagnostics.
pub enum DedicatedClient {
    Path(NeovimClient<Connection>),
    #[cfg(not(target_arch = "wasm32"))]
    Tcp(NeovimClient<tokio::net::TcpStream>),
}

impl DedicatedClient {
    pub async fn connect(target: &str) -> Result<Self, String> {
        match classify_target(target) {
            TargetKind::Path => {
                let mut client = NeovimClient::default();
                client
                    .connect_path(target)
                    .await
                    .map_err(|error| format!("cannot open dedicated RPC channel: {error}"))?;
                Ok(DedicatedClient::Path(client))
            }
            TargetKind::Tcp => {
                let mut client = NeovimClient::<tokio::net::TcpStream>::default();
                client
                    .connect_tcp(target)
                    .await
                    .map_err(|error| format!("cannot open dedicated RPC channel: {error}"))?;
                Ok(DedicatedClient::Tcp(client))
            }
        }
    }

    fn client_trait(&self) -> &dyn NeovimClientTrait {
        match self {
            DedicatedClient::Path(client) => client,
            DedicatedClient::Tcp(client) => client,
        }
    }

    async fn execute_lua_bounded(
        &self,
        code: &str,
        args: Vec<rmpv::Value>,
        limit: Duration,
    ) -> Result<rmpv::Value, String> {
        self.client_trait()
            .execute_lua_bounded(code, args, limit)
            .await
            .map_err(|error| error.to_string())
    }

    pub async fn ui_attach(&self, width: u16, height: u16) -> Result<(), String> {
        match self {
            DedicatedClient::Path(client) => client
                .ui_attach(i64::from(width), i64::from(height))
                .await
                .map_err(|error| error.to_string()),
            DedicatedClient::Tcp(client) => client
                .ui_attach(i64::from(width), i64::from(height))
                .await
                .map_err(|error| error.to_string()),
        }
    }

    pub async fn ui_detach(&self) -> Result<(), String> {
        match self {
            DedicatedClient::Path(client) => {
                client.ui_detach().await.map_err(|error| error.to_string())
            }
            DedicatedClient::Tcp(client) => {
                client.ui_detach().await.map_err(|error| error.to_string())
            }
        }
    }

    pub fn subscribe_redraw(
        &self,
    ) -> Option<tokio::sync::broadcast::Receiver<crate::neovim::client::Notification>> {
        match self {
            DedicatedClient::Path(client) => client.subscribe_redraw(),
            DedicatedClient::Tcp(client) => client.subscribe_redraw(),
        }
    }

    pub async fn clear_caches(&self) {
        match self {
            DedicatedClient::Path(client) => client.clear_caches().await,
            #[cfg(not(target_arch = "wasm32"))]
            DedicatedClient::Tcp(client) => client.clear_caches().await,
        }
    }

    pub fn is_alive(&self) -> bool {
        self.client_trait().is_alive()
    }

    pub async fn disconnect(&self) -> Result<String, String> {
        self.client_trait()
            .disconnect()
            .await
            .map_err(|error| error.to_string())
    }
}

#[derive(Debug, Clone)]
pub struct LiveDenied {
    pub code: &'static str,
    pub message: String,
    pub data: Value,
}

impl LiveDenied {
    pub(crate) fn new(code: &'static str, message: impl Into<String>) -> Self {
        let message = message.into();
        Self {
            code,
            message: message.clone(),
            data: json!({ "error_type": code, "message": message }),
        }
    }

    pub fn into_mcp(self) -> McpError {
        McpError::invalid_request(self.message, Some(self.data))
    }
}

pub struct LiveGrant {
    pub handle_id: String,
    pub session_id: String,
    pub connection_id: String,
    pub generation: u64,
    pub target: String,
    pub identity: crate::neovim::InstanceIdentity,
    pub permissions: Vec<LivePermission>,
    pub created_at: String,
    pub expires_at: String,
    pub expires_instant: Instant,
    pub dedicated: Arc<DedicatedClient>,
    pub runtime: Arc<UiRuntime>,
    pub attached: AtomicBool,
    pub revoked: AtomicBool,
    pub revoke_reason: StdMutex<Option<String>>,
    pub revoke_code: StdMutex<Option<&'static str>>,
    pub input_gate: AsyncMutex<()>,
}

impl LiveGrant {
    pub fn has(&self, permission: LivePermission) -> bool {
        self.permissions.contains(&permission)
    }

    pub fn permission_names(&self) -> Vec<&'static str> {
        self.permissions
            .iter()
            .map(|permission| permission.as_str())
            .collect()
    }

    pub fn revoke_reason(&self) -> Option<String> {
        self.revoke_reason
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Synchronously invalidate the grant: stop new requests, wake waiting
    /// operations and drop the working-instance frame history. The UI detach
    /// and dedicated channel close happen asynchronously in `release_own_ui`.
    pub fn mark_revoked(&self, reason: impl Into<String>) -> bool {
        self.mark_revoked_with_code(reason, "authorization_revoked")
    }

    /// Invalidate a grant because its bound target connection/generation is
    /// gone. This reports `authorization_invalidated` on later requests.
    pub fn mark_invalidated(&self, reason: impl Into<String>) -> bool {
        self.mark_revoked_with_code(reason, "authorization_invalidated")
    }

    pub fn mark_revoked_with_code(&self, reason: impl Into<String>, code: &'static str) -> bool {
        let first = !self.revoked.swap(true, Ordering::SeqCst);
        if first {
            *self
                .revoke_reason
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(reason.into());
            *self
                .revoke_code
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(code);
            self.runtime.cancel_waits();
            self.runtime.close();
        }
        first
    }

    pub fn revoked_code(&self) -> &'static str {
        self.revoke_code
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .unwrap_or("authorization_revoked")
    }

    /// Detach only the UI attachment and channel created by this server. The
    /// target process, buffers, window size and original UI stay untouched.
    pub async fn release_own_ui(&self) -> Value {
        let was_attached = self.attached.swap(false, Ordering::SeqCst);
        let mut detach_ok = true;
        let mut detach_error = None;
        if was_attached {
            match timeout(Duration::from_secs(1), self.dedicated.ui_detach()).await {
                Ok(Ok(())) => {}
                Ok(Err(error)) => {
                    detach_ok = false;
                    detach_error = Some(error);
                }
                Err(_) => {
                    detach_ok = false;
                    detach_error = Some("ui detach timed out".to_string());
                }
            }
        }
        let _ = self.dedicated.disconnect().await;
        json!({
            "owned_ui_attached": was_attached,
            "ui_detached": detach_ok,
            "detach_error": detach_error,
            "target_process_preserved": true,
            "target_size_preserved": true,
            "target_bytes_preserved": true,
        })
    }

    pub async fn revoke_and_release(&self, reason: impl Into<String>) -> Value {
        self.mark_revoked(reason);
        let cleanup = self.release_own_ui().await;
        let mut info = self.describe();
        if let Some(map) = info.as_object_mut() {
            map.insert("status".to_string(), json!("revoked"));
            map.insert("cleanup".to_string(), cleanup);
        }
        info
    }

    pub fn describe(&self) -> Value {
        let attached = self.attached.load(Ordering::SeqCst);
        let status = if self.revoked.load(Ordering::SeqCst) {
            "revoked"
        } else {
            "granted"
        };
        json!({
            "handle_id": self.handle_id,
            "handle": self.handle_id,
            "status": status,
            "authorization_status": status,
            "permissions": self.permission_names(),
            "target": {
                "connection_id": self.connection_id,
                "generation": self.generation,
                "address": self.target,
                "identity": self.identity,
            },
            "created_at": self.created_at,
            "expires_at": self.expires_at,
            "expires_in_ms": self.expires_instant.saturating_duration_since(Instant::now()).as_millis() as u64,
            "no_implicit_renewal": true,
            "attached": attached,
            "revoke_reason": self.revoke_reason(),
            "capabilities": live_capabilities(&self.permissions, attached),
        })
    }
}

pub fn live_capabilities(permissions: &[LivePermission], attached: bool) -> Value {
    let observe = permissions.contains(&LivePermission::Observe);
    let input = permissions.contains(&LivePermission::Input);
    json!({
        "mode": "live",
        "text_source": "independent grid",
        "input": if input { "requires input permission" } else { "denied" },
        "resize": "forbidden",
        "image": null,
        "attached": attached,
        "supports": {
            "live_ui": true,
            "observe": observe,
            "wait": observe,
            "diff": observe,
            "assert": observe,
            "input": input,
            "resize": false,
            "image": false,
        },
        "source": "declared",
    })
}

fn plugin_response(value: Value) -> Result<Value, LiveDenied> {
    let error = value
        .get("error")
        .or_else(|| value.get("data").and_then(|data| data.get("error")));
    if let Some(error) = error {
        let code = error
            .get("code")
            .and_then(Value::as_str)
            .unwrap_or("plugin_call_failed");
        let message = error
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("plugin call failed");
        let mapped = match code {
            "plugin_missing" => "plugin_missing",
            "plugin_method_missing" => "plugin_incompatible",
            "busy" => "busy",
            "collector_install_failed" => "collector_install_failed",
            "collector_invalid_receipt" => "collector_invalid_receipt",
            "collector_module_missing" => "collector_module_missing",
            "not_reserved" => "not_reserved",
            "authorization_revoked" => "authorization_revoked",
            "invalid_params" => "invalid_params",
            "hook_conflict" => "hook_conflict",
            "unsupported_capability" => "unsupported_capability",
            "scope_denied" => "scope_denied",
            "hit_evicted" => "hit_evicted",
            "invalid_hit" => "invalid_hit",
            _ => "plugin_call_failed",
        };
        return Err(LiveDenied::new(mapped, message.to_string()));
    }
    Ok(value.get("data").cloned().unwrap_or(Value::Null))
}

pub(crate) async fn plugin_call(
    client: &DedicatedClient,
    method: &str,
    args: Vec<Value>,
    limit: Duration,
) -> Result<Value, LiveDenied> {
    let payload = json!({ "method": method, "args": args });
    let encoded = serde_json::to_string(&payload)
        .map_err(|error| LiveDenied::new("invalid_params", error.to_string()))?;
    let raw = client
        .execute_lua_bounded(PLUGIN_CALL_LUA, vec![rmpv::Value::from(encoded)], limit)
        .await
        .map_err(|error| LiveDenied::new("target_rpc_failed", error))?;
    let value = convert_nvim_value_to_json(raw)
        .map_err(|error| LiveDenied::new("target_rpc_failed", error.to_string()))?;
    plugin_response(value)
}

/// Call a plugin method over the normal shared connection (not the dedicated
/// channel), used only for lightweight frozen-copy revocation checks.
pub(crate) async fn plugin_call_shared(
    client: &SharedNeovimClient,
    method: &str,
    args: Vec<Value>,
    limit: Duration,
) -> Result<Value, LiveDenied> {
    let payload = json!({ "method": method, "args": args });
    let encoded = serde_json::to_string(&payload)
        .map_err(|error| LiveDenied::new("invalid_params", error.to_string()))?;
    let raw = client
        .execute_lua_bounded(PLUGIN_CALL_LUA, vec![rmpv::Value::from(encoded)], limit)
        .await
        .map_err(|error| LiveDenied::new("target_rpc_failed", error.to_string()))?;
    let value = convert_nvim_value_to_json(raw)
        .map_err(|error| LiveDenied::new("target_rpc_failed", error.to_string()))?;
    plugin_response(value)
}

pub(crate) async fn probe_identity_dedicated(client: &DedicatedClient) -> Result<Value, String> {
    let raw = client
        .execute_lua_bounded(
            "return vim.json.encode({ pid = vim.fn.getpid(), cwd = vim.fn.getcwd(), servername = vim.v.servername, version = tostring(vim.version()) })",
            Vec::new(),
            Duration::from_secs(2),
        )
        .await?;
    let text = raw.as_str().ok_or("identity probe did not return JSON")?;
    serde_json::from_str(text).map_err(|error| error.to_string())
}

pub(crate) fn identity_matches_original(
    original: &crate::neovim::InstanceIdentity,
    actual: &Value,
) -> bool {
    let pid = actual.get("pid").and_then(Value::as_u64);
    let servername = actual.get("servername").and_then(Value::as_str);
    let cwd = actual.get("cwd").and_then(Value::as_str);
    let pid_ok = match (original.pid, pid) {
        (Some(expected), Some(found)) => expected == found,
        (None, _) => true,
        (Some(_), None) => false,
    };
    let server_ok = match (original.servername.as_deref(), servername) {
        (Some(expected), Some(found)) if !expected.is_empty() => expected == found,
        _ => true,
    };
    let cwd_ok = match (original.cwd.as_deref(), cwd) {
        (Some(expected), Some(found)) => expected == found,
        _ => true,
    };
    pid_ok && server_ok && cwd_ok
}

fn revoke_and_spawn_release(grant: &Arc<LiveGrant>, reason: impl Into<String>) {
    grant.mark_revoked(reason);
    let grant = Arc::clone(grant);
    tokio::spawn(async move {
        let _ = grant.release_own_ui().await;
    });
}

async fn verify_active(
    server: &NeovimMcpServer,
    grant: &Arc<LiveGrant>,
    check_plugin: bool,
    check_identity: bool,
) -> Result<(), LiveDenied> {
    if grant.session_id != server.debug_session.id() {
        return Err(LiveDenied::new(
            "cross_session_handle",
            "this authorization handle belongs to another MCP session",
        ));
    }
    if grant.revoked.load(Ordering::SeqCst) {
        let reason = grant
            .revoke_reason()
            .unwrap_or_else(|| "revoked".to_string());
        let code = grant.revoked_code();
        return Err(LiveDenied::new(
            code,
            format!("live authorization is no longer valid ({code}): {reason}"),
        ));
    }
    if Instant::now() >= grant.expires_instant {
        grant.mark_revoked_with_code("authorization expired", "authorization_expired");
        let grant_release = Arc::clone(grant);
        tokio::spawn(async move {
            let _ = grant_release.release_own_ui().await;
        });
        return Err(LiveDenied::new(
            "authorization_expired",
            "live authorization expired; request a new grant",
        ));
    }
    let pinned = match server.get_connection_pinned(&grant.connection_id) {
        Ok(pinned) => pinned,
        Err(_) => {
            revoke_and_spawn_release(grant, "target connection disconnected");
            return Err(LiveDenied::new(
                "authorization_invalidated",
                "the authorized target connection is no longer available",
            ));
        }
    };
    if pinned.generation != grant.generation {
        revoke_and_spawn_release(grant, "target connection generation changed");
        return Err(LiveDenied::new(
            "authorization_invalidated",
            "the target connection was replaced; the old authorization is invalid",
        ));
    }
    if !pinned.client.is_alive() || !grant.dedicated.is_alive() {
        revoke_and_spawn_release(grant, "target disconnected");
        return Err(LiveDenied::new(
            "authorization_invalidated",
            "the target or its dedicated channel disconnected",
        ));
    }
    if check_identity {
        let actual = probe_identity_dedicated(&grant.dedicated)
            .await
            .map_err(|error| LiveDenied::new("target_rpc_failed", error))?;
        if !identity_matches_original(&grant.identity, &actual) {
            revoke_and_spawn_release(grant, "target identity changed");
            return Err(LiveDenied::new(
                "authorization_invalidated",
                "the target process identity no longer matches the authorization",
            ));
        }
    }
    if check_plugin {
        match plugin_call(
            &grant.dedicated,
            "status_by_handle",
            vec![json!(grant.handle_id)],
            Duration::from_millis(800),
        )
        .await
        {
            Ok(status) => {
                let revoked = status
                    .get("revoked")
                    .and_then(Value::as_bool)
                    .unwrap_or(false)
                    || status
                        .get("decision")
                        .and_then(Value::as_str)
                        .is_some_and(|decision| decision == "revoked");
                if revoked {
                    let reason = status
                        .get("reason")
                        .and_then(Value::as_str)
                        .unwrap_or("revoked in Neovim")
                        .to_string();
                    revoke_and_spawn_release(grant, format!("local user revoked: {reason}"));
                    return Err(LiveDenied::new(
                        "authorization_revoked",
                        "live authorization was revoked by the local user",
                    ));
                }
                let pid_ok = match (
                    grant.identity.pid,
                    status.get("pid").and_then(Value::as_u64),
                ) {
                    (Some(expected), Some(found)) => expected == found,
                    _ => true,
                };
                let server_ok = match (
                    grant.identity.servername.as_deref(),
                    status.get("servername").and_then(Value::as_str),
                ) {
                    (Some(expected), Some(found)) if !expected.is_empty() => expected == found,
                    _ => true,
                };
                if !pid_ok || !server_ok {
                    revoke_and_spawn_release(grant, "target identity changed");
                    return Err(LiveDenied::new(
                        "authorization_invalidated",
                        "the local plugin reports a different target identity",
                    ));
                }
            }
            Err(error) if matches!(error.code, "plugin_missing" | "plugin_incompatible") => {
                revoke_and_spawn_release(grant, "plugin missing");
                return Err(LiveDenied::new(
                    "plugin_missing",
                    "the nvim-mcp.ui plugin is no longer available on the target",
                ));
            }
            Err(error) if error.code == "target_rpc_failed" => {
                if !grant.dedicated.is_alive() {
                    revoke_and_spawn_release(grant, "target disconnected");
                    return Err(LiveDenied::new(
                        "authorization_invalidated",
                        "the dedicated channel disconnected",
                    ));
                }
                // A busy target may not answer the lightweight revocation
                // poll in time; callers still recheck before sending input.
                if check_identity {
                    return Err(error);
                }
            }
            Err(_) => {
                // Transient plugin status failure is not itself revocation.
            }
        }
    }
    Ok(())
}

pub(crate) struct ResolvedTarget {
    pub(crate) connection_id: String,
    pub(crate) generation: u64,
    pub(crate) target: String,
    pub(crate) client: SharedNeovimClient,
}

pub(crate) fn resolve_target(
    server: &NeovimMcpServer,
    connection_id: Option<&str>,
    target: Option<&str>,
) -> Result<ResolvedTarget, LiveDenied> {
    let mut matches: Vec<(String, u64, String, SharedNeovimClient)> = Vec::new();
    if let Some(connection_id) = connection_id {
        let Some(record) = server
            .nvim_clients
            .get(connection_id)
            .map(|entry| entry.value().clone())
        else {
            return Err(LiveDenied::new(
                "unknown_connection",
                format!("unknown connection: {connection_id}"),
            ));
        };
        if !record.client.is_alive() {
            return Err(LiveDenied::new(
                "target_disconnected",
                format!("connection {connection_id} is not alive"),
            ));
        }
        let address = record
            .target
            .clone()
            .or_else(|| record.client.target())
            .ok_or_else(|| {
                LiveDenied::new(
                    "target_unknown",
                    "connection has no target address".to_string(),
                )
            })?;
        if let Some(requested) = target
            && requested != address
        {
            return Err(LiveDenied::new(
                "target_mismatch",
                format!("connection {connection_id} is {address}, not {requested}"),
            ));
        }
        matches.push((
            connection_id.to_string(),
            record.generation,
            address,
            record.client,
        ));
    } else if let Some(target) = target {
        for entry in server.nvim_clients.iter() {
            let record = entry.value();
            if !record.client.is_alive() {
                continue;
            }
            let address = record.target.clone().or_else(|| record.client.target());
            if address.as_deref() == Some(target) {
                matches.push((
                    entry.key().clone(),
                    record.generation,
                    target.to_string(),
                    record.client.clone(),
                ));
            }
        }
        if matches.is_empty() {
            return Err(LiveDenied::new(
                "target_not_found",
                format!("no live connection matches target {target}"),
            ));
        }
        if matches.len() > 1 {
            return Err(LiveDenied::new(
                "target_ambiguous",
                format!("target {target} matches more than one connection; specify connection_id"),
            ));
        }
    } else {
        for entry in server.nvim_clients.iter() {
            let record = entry.value();
            if !record.client.is_alive() {
                continue;
            }
            if let Some(address) = record.target.clone().or_else(|| record.client.target()) {
                matches.push((
                    entry.key().clone(),
                    record.generation,
                    address,
                    record.client.clone(),
                ));
            }
        }
        if matches.is_empty() {
            return Err(LiveDenied::new(
                "target_not_found",
                "no live Neovim connection is available; specify connection_id or target",
            ));
        }
        if matches.len() > 1 {
            return Err(LiveDenied::new(
                "target_ambiguous",
                format!(
                    "{} live instances match; specify connection_id or target to select one",
                    matches.len()
                ),
            ));
        }
    }
    let (connection_id, generation, target, client) = matches.remove(0);
    Ok(ResolvedTarget {
        connection_id,
        generation,
        target,
        client,
    })
}

fn normalize_permissions(req: &LiveUiRequest) -> Result<Vec<LivePermission>, LiveDenied> {
    let mut permissions = Vec::new();
    if let Some(list) = &req.permissions {
        if list.is_empty() {
            return Err(LiveDenied::new(
                "invalid_params",
                "permissions must include observe and/or input",
            ));
        }
        permissions.extend(list.iter().copied());
    }
    if req.observe == Some(true) {
        permissions.push(LivePermission::Observe);
    }
    if req.input == Some(true) {
        permissions.push(LivePermission::Input);
    }
    if permissions.is_empty() {
        if req.observe == Some(false) && req.input == Some(false) {
            return Err(LiveDenied::new(
                "invalid_params",
                "at least one permission is required",
            ));
        }
        permissions.push(LivePermission::Observe);
    }
    permissions.sort_by_key(|permission| permission.as_str());
    permissions.dedup();
    Ok(permissions)
}

fn random_token(prefix: &str, seed: &str) -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let counter = COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or_default();
    let hash = blake3::hash(format!("{seed}:{nanos}:{counter}").as_bytes());
    format!("{prefix}-{}", &hash.to_hex()[..12])
}

pub(crate) async fn existing_ui_size(
    client: &SharedNeovimClient,
) -> Result<(u16, u16), LiveDenied> {
    let raw = client
        .execute_lua_bounded(EXISTING_UI_SIZE_LUA, Vec::new(), Duration::from_secs(2))
        .await
        .map_err(|error| LiveDenied::new("target_rpc_failed", error.to_string()))?;
    let text = raw
        .as_str()
        .ok_or_else(|| LiveDenied::new("target_rpc_failed", "UI size probe was not JSON"))?;
    let value: Value = serde_json::from_str(text)
        .map_err(|error| LiveDenied::new("target_rpc_failed", error.to_string()))?;
    let cols = value.get("cols").and_then(Value::as_u64).unwrap_or(80) as u16;
    let rows = value.get("rows").and_then(Value::as_u64).unwrap_or(24) as u16;
    Ok((cols.max(1), rows.max(1)))
}

pub async fn handle_debug_ui(
    server: &NeovimMcpServer,
    req: LiveUiRequest,
) -> Result<CallToolResult, McpError> {
    server.debug_session.reap_idle().await;
    match req.action {
        LiveUiAction::Request => request_grant(server, &req).await,
        LiveUiAction::List => {
            let grants = server.debug_session.list_live_grants();
            Ok(tool_result(envelope(
                json!({ "session_id": server.debug_session.id() }),
                json!({ "grants": grants }),
                Vec::new(),
                None,
            ))?)
        }
        action => {
            let handle_id = req.handle_id.clone().ok_or_else(|| {
                LiveDenied::new("invalid_params", "handle_id is required").into_mcp()
            })?;
            let grant = server.debug_session.live_grant(&handle_id).ok_or_else(|| {
                LiveDenied::new(
                    "unknown_authorization_handle",
                    format!("unknown or expired authorization handle: {handle_id}"),
                )
                .into_mcp()
            })?;
            if grant.session_id != server.debug_session.id() {
                return Err(LiveDenied::new(
                    "cross_session_handle",
                    "this authorization handle belongs to another MCP session",
                )
                .into_mcp());
            }
            if let Some(connection_id) = &req.connection_id
                && connection_id != &grant.connection_id
            {
                return Err(LiveDenied::new(
                    "target_mismatch",
                    format!(
                        "authorization handle {handle_id} belongs to connection {}, not {connection_id}",
                        grant.connection_id
                    ),
                )
                .into_mcp());
            }
            let (data, warnings, final_check) = match action {
                LiveUiAction::Attach => attach_grant(server, &grant, &req).await?,
                LiveUiAction::Observe => observe_grant(server, &grant, &req).await?,
                LiveUiAction::Wait => wait_grant(server, &grant, &req).await?,
                LiveUiAction::Diff => diff_grant(server, &grant, &req).await?,
                LiveUiAction::Assert => assert_grant(server, &grant, &req).await?,
                LiveUiAction::Input => input_grant(server, &grant, &req).await?,
                LiveUiAction::Detach => {
                    let cleanup = grant.revoke_and_release("detached").await;
                    let data = json!({
                        "handle_id": handle_id,
                        "detached": true,
                        "revoked": true,
                        "status": "detached",
                        "cleanup": cleanup.get("cleanup").cloned().unwrap_or(Value::Null),
                        "target_preserved": true,
                    });
                    (data, Vec::new(), false)
                }
                LiveUiAction::Revoke => {
                    let cleanup = grant.revoke_and_release("revoked by caller").await;
                    let data = json!({
                        "handle_id": handle_id,
                        "revoked": true,
                        "status": "revoked",
                        "cleanup": cleanup.get("cleanup").cloned().unwrap_or(Value::Null),
                        "target_preserved": true,
                    });
                    (data, Vec::new(), false)
                }
                LiveUiAction::Request | LiveUiAction::List => unreachable!("handled above"),
            };
            if final_check && let Err(denied) = verify_active(server, &grant, true, false).await {
                if denied.code == "authorization_revoked" {
                    let _ = grant.release_own_ui().await;
                }
                return Err(denied.into_mcp());
            }
            let target = json!({
                "session_id": server.debug_session.id(),
                "handle_id": handle_id,
                "connection_id": grant.connection_id,
                "generation": grant.generation,
            });
            Ok(tool_result(envelope(target, data, warnings, None))?)
        }
    }
}

async fn request_grant(
    server: &NeovimMcpServer,
    req: &LiveUiRequest,
) -> Result<CallToolResult, McpError> {
    let resolved = resolve_target(server, req.connection_id.as_deref(), req.target.as_deref())
        .map_err(LiveDenied::into_mcp)?;
    let permissions = normalize_permissions(req).map_err(LiveDenied::into_mcp)?;
    let ttl_ms = req
        .ttl_ms
        .unwrap_or(DEFAULT_LIVE_TTL_MS)
        .clamp(1, MAX_LIVE_TTL_MS);
    let approval_timeout_ms = req
        .approval_timeout_ms
        .or(req.timeout_ms)
        .unwrap_or(DEFAULT_APPROVAL_TIMEOUT_MS)
        .clamp(1, MAX_APPROVAL_TIMEOUT_MS);

    // Probe the target identity over the normal pinned connection.
    let identity = crate::neovim::probe_identity(
        resolved.client.as_ref(),
        identity_scope_for(&resolved.target),
        Duration::from_secs(2),
    )
    .await
    .map_err(|error| {
        LiveDenied::new(
            "target_rpc_failed",
            format!("identity probe failed: {error}"),
        )
        .into_mcp()
    })?;

    let dedicated = Arc::new(
        DedicatedClient::connect(&resolved.target)
            .await
            .map_err(|message| LiveDenied::new("dedicated_channel_failed", message).into_mcp())?,
    );
    let dedicated_identity = match probe_identity_dedicated(&dedicated).await {
        Ok(identity) => identity,
        Err(error) => {
            let _ = dedicated.disconnect().await;
            return Err(LiveDenied::new("dedicated_channel_failed", error).into_mcp());
        }
    };
    if !identity_matches_original(&identity, &dedicated_identity) {
        let _ = dedicated.disconnect().await;
        return Err(LiveDenied::new(
            "target_mismatch",
            "the dedicated RPC channel answered from a different process",
        )
        .into_mcp());
    }

    // The local plugin must already be installed on the target; it is never
    // injected or emulated by the server.
    if let Err(denied) =
        plugin_call(&dedicated, "available", Vec::new(), Duration::from_secs(2)).await
    {
        let _ = dedicated.disconnect().await;
        return Err(denied.into_mcp());
    }

    let session_id = server.debug_session.id().to_string();
    let seed = format!(
        "{session_id}:{}:{}:{}",
        resolved.connection_id, resolved.generation, resolved.target
    );
    let handle_id = random_token("ui", &seed);
    let challenge = random_token("ch", &seed);
    let nonce = random_token("nonce", &seed);
    let expires_instant = Instant::now() + Duration::from_millis(ttl_ms);
    let expires_at_ms = (chrono::Utc::now() + chrono::Duration::milliseconds(ttl_ms as i64))
        .timestamp_millis() as u64;
    let (cols, rows) = existing_ui_size(&resolved.client).await.map_err(|denied| {
        let dedicated = Arc::clone(&dedicated);
        tokio::spawn(async move {
            let _ = dedicated.disconnect().await;
        });
        denied.into_mcp()
    })?;
    let permission_names: Vec<String> = permissions
        .iter()
        .map(|permission| permission.as_str().to_string())
        .collect();
    let present_args = json!({
        "challenge": challenge,
        "nonce": nonce,
        "handle_id": handle_id,
        "session_id": session_id,
        "connection_id": resolved.connection_id,
        "generation": resolved.generation,
        "target": resolved.target,
        "permissions": permission_names,
        "ttl_ms": ttl_ms,
        "expires_at_ms": expires_at_ms,
        "size": { "cols": cols, "rows": rows },
    });
    if let Err(denied) = plugin_call(
        &dedicated,
        "present",
        vec![present_args],
        Duration::from_secs(2),
    )
    .await
    {
        let _ = dedicated.disconnect().await;
        return Err(denied.into_mcp());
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
            let _ = dedicated.disconnect().await;
            return Err(LiveDenied::new(
                "authorization_timeout",
                format!(
                    "the local confirmation prompt was not answered within {approval_timeout_ms} ms"
                ),
            )
            .into_mcp());
        }
        // The connection generation must still match while waiting for the
        // local user to decide.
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
                let _ = dedicated.disconnect().await;
                return Err(LiveDenied::new(
                    "authorization_invalidated",
                    "the target connection changed while waiting for approval",
                )
                .into_mcp());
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
                    let _ = dedicated.disconnect().await;
                    return Err(LiveDenied::new(
                        "invalid_confirmation",
                        "the local plugin did not record the challenge",
                    )
                    .into_mcp());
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
                        let _ = dedicated.disconnect().await;
                        return Err(LiveDenied::new(
                            "authorization_denied",
                            format!("the local user did not authorize live access: {reason}"),
                        )
                        .into_mcp());
                    }
                    "allow" => {
                        // Validate every binding field; a forged or incomplete
                        // confirmation field is refused without attaching.
                        let expected_permissions = permissions
                            .iter()
                            .map(|permission| permission.as_str().to_string())
                            .collect::<Vec<_>>();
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
                        let fields_ok = status.get("challenge").and_then(Value::as_str)
                            == Some(challenge.as_str())
                            && status.get("nonce").and_then(Value::as_str) == Some(nonce.as_str())
                            && status.get("handle_id").and_then(Value::as_str)
                                == Some(handle_id.as_str())
                            && status.get("session_id").and_then(Value::as_str)
                                == Some(session_id.as_str())
                            && status.get("connection_id").and_then(Value::as_str)
                                == Some(resolved.connection_id.as_str())
                            && status.get("generation").and_then(Value::as_u64)
                                == Some(resolved.generation)
                            && status.get("pid").and_then(Value::as_u64) == identity.pid
                            && identity_matches_original(
                                &identity,
                                &json!({
                                    "pid": status.get("pid").cloned().unwrap_or(Value::Null),
                                    "servername": status.get("servername").cloned().unwrap_or(Value::Null),
                                }),
                            )
                            && actual_permissions == expected_permissions;
                        if !fields_ok {
                            let _ = plugin_call(
                                &dedicated,
                                "revoke",
                                vec![json!(handle_id), json!("invalid confirmation fields")],
                                Duration::from_millis(500),
                            )
                            .await;
                            let _ = dedicated.disconnect().await;
                            return Err(LiveDenied::new(
                                "invalid_confirmation",
                                "the confirmation response did not match the challenge, target identity, session or permissions",
                            )
                            .into_mcp());
                        }
                        break "allow";
                    }
                    other => {
                        let _ = dedicated.disconnect().await;
                        return Err(LiveDenied::new(
                            "invalid_confirmation",
                            format!("unknown confirmation decision: {other}"),
                        )
                        .into_mcp());
                    }
                }
            }
            Err(error) if matches!(error.code, "plugin_missing" | "plugin_incompatible") => {
                let _ = dedicated.disconnect().await;
                return Err(error.into_mcp());
            }
            Err(error) if error.code == "target_rpc_failed" => {
                if !dedicated.is_alive() {
                    let _ = dedicated.disconnect().await;
                    return Err(LiveDenied::new(
                        "target_disconnected",
                        "the dedicated channel disconnected during confirmation",
                    )
                    .into_mcp());
                }
            }
            Err(_) => {}
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    };
    debug_assert_eq!(decision, "allow");

    // Recheck the pinned connection after approval.
    let pinned = server
        .get_connection_pinned(&resolved.connection_id)
        .map_err(|_| {
            LiveDenied::new(
                "authorization_invalidated",
                "the target connection disappeared after approval",
            )
            .into_mcp()
        })?;
    if pinned.generation != resolved.generation {
        let _ = dedicated.disconnect().await;
        return Err(LiveDenied::new(
            "authorization_invalidated",
            "the target connection was replaced while approving",
        )
        .into_mcp());
    }
    let dedicated_after = probe_identity_dedicated(&dedicated)
        .await
        .map_err(|error| LiveDenied::new("target_rpc_failed", error).into_mcp())?;
    if !identity_matches_original(&identity, &dedicated_after) {
        let _ = dedicated.disconnect().await;
        return Err(LiveDenied::new(
            "authorization_invalidated",
            "the target identity changed while approving",
        )
        .into_mcp());
    }

    let runtime = UiRuntime::new(
        session_id.clone(),
        format!("live-{handle_id}"),
        cols.max(1),
        rows.max(1),
    );
    let grant = Arc::new(LiveGrant {
        handle_id: handle_id.clone(),
        session_id: session_id.clone(),
        connection_id: resolved.connection_id.clone(),
        generation: resolved.generation,
        target: resolved.target.clone(),
        identity,
        permissions,
        created_at: now_rfc3339(),
        expires_at: (chrono::Utc::now() + chrono::Duration::milliseconds(ttl_ms as i64))
            .to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
        expires_instant,
        dedicated,
        runtime,
        attached: AtomicBool::new(false),
        revoked: AtomicBool::new(false),
        revoke_reason: StdMutex::new(None),
        revoke_code: StdMutex::new(None),
        input_gate: AsyncMutex::new(()),
    });
    server.debug_session.insert_live_grant(Arc::clone(&grant));
    let mut warnings = Vec::new();
    if grant.has(LivePermission::Input) {
        warnings.push(
            "input permission allows arbitrary editor operations on the target instance; it can change or discard unsaved buffers".to_string(),
        );
    }
    warnings
        .push("the grant is not renewed implicitly; request a new grant after expiry".to_string());
    let data = grant.describe();
    tool_result(envelope(
        json!({
            "session_id": session_id,
            "handle_id": handle_id,
            "connection_id": resolved.connection_id,
            "target": resolved.target,
        }),
        data,
        warnings,
        None,
    ))
}

async fn attach_grant(
    server: &NeovimMcpServer,
    grant: &Arc<LiveGrant>,
    _req: &LiveUiRequest,
) -> Result<(Value, Vec<String>, bool), McpError> {
    verify_active(server, grant, true, true)
        .await
        .map_err(LiveDenied::into_mcp)?;
    if grant.attached.load(Ordering::SeqCst) {
        let frame = grant.runtime.latest().ok();
        let mut data = grant.describe();
        if let Some(map) = data.as_object_mut() {
            map.insert(
                "frame_id".to_string(),
                json!(frame.as_ref().map(|frame| frame.frame_id.clone())),
            );
            map.insert(
                "seq".to_string(),
                json!(frame.as_ref().map(|frame| frame.seq)),
            );
            map.insert(
                "size".to_string(),
                json!({
                    "cols": frame.as_ref().map(|f| f.width),
                    "rows": frame.as_ref().map(|f| f.height),
                }),
            );
            map.insert("already_attached".to_string(), json!(true));
        }
        return Ok((data, Vec::new(), false));
    }
    let (cols, rows) = {
        let pinned = server
            .get_connection_pinned(&grant.connection_id)
            .map_err(|_| {
                LiveDenied::new(
                    "authorization_invalidated",
                    "the target connection is no longer available",
                )
                .into_mcp()
            })?;
        existing_ui_size(&pinned.client)
            .await
            .map_err(LiveDenied::into_mcp)?
    };
    if usize::from(cols) > crate::neovim::ui::grid::MAX_GRID_COLS
        || usize::from(rows) > crate::neovim::ui::grid::MAX_GRID_ROWS
    {
        return Err(LiveDenied::new(
            "unsupported_dimensions",
            format!("existing UI size {cols}x{rows} exceeds the supported 500x200 grid"),
        )
        .into_mcp());
    }
    let receiver = grant.dedicated.subscribe_redraw().ok_or_else(|| {
        LiveDenied::new(
            "dedicated_channel_failed",
            "the dedicated channel cannot deliver redraw notifications",
        )
        .into_mcp()
    })?;
    grant.runtime.set_persistent(true);
    grant.runtime.spawn_redraw_consumer(receiver);
    let (_generation, before_seq) =
        grant
            .runtime
            .prepare_attach(cols, rows, false, "live grant attach");
    let attach_result = timeout(
        Duration::from_secs(3),
        grant.dedicated.ui_attach(cols, rows),
    )
    .await;
    let attach_error = match attach_result {
        Ok(Ok(())) => None,
        Ok(Err(error)) => Some(error),
        Err(_) => Some("nvim_ui_attach timed out".to_string()),
    };
    if let Some(error) = attach_error {
        grant
            .revoke_reason
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .replace(format!("ui attach failed: {error}"));
        grant.revoked.store(true, Ordering::SeqCst);
        grant.runtime.cancel_waits();
        grant.runtime.close();
        let _ = grant.release_own_ui().await;
        return Err(LiveDenied::new(
            "ui_attach_failed",
            format!(
                "dedicated UI attach failed while the normal connection stayed usable: {error}"
            ),
        )
        .into_mcp());
    }
    let deadline = Instant::now() + ATTACH_TIMEOUT;
    match grant
        .runtime
        .wait_for_frame(before_seq, Some(cols), Some(rows), deadline)
        .await
    {
        Ok(frame) => {
            grant.attached.store(true, Ordering::SeqCst);
            let mut data = grant.describe();
            if let Some(map) = data.as_object_mut() {
                map.insert("attached".to_string(), json!(true));
                map.insert("size".to_string(), json!({ "cols": cols, "rows": rows }));
                map.insert("cols".to_string(), json!(cols));
                map.insert("rows".to_string(), json!(rows));
                map.insert("width".to_string(), json!(cols));
                map.insert("height".to_string(), json!(rows));
                map.insert("frame_id".to_string(), json!(frame.frame_id));
                map.insert("seq".to_string(), json!(frame.seq));
                map.insert("source".to_string(), json!("independent grid"));
                map.insert("mode".to_string(), json!(frame.mode));
                map.insert(
                    "cursor".to_string(),
                    json!({
                        "row": frame.cursor.row,
                        "col": frame.cursor.col,
                    }),
                );
                map.insert("lines".to_string(), json!(frame.lines));
                map.insert(
                    "capabilities".to_string(),
                    live_capabilities(&grant.permissions, true),
                );
            }
            Ok((data, Vec::new(), false))
        }
        Err(error) => {
            grant.mark_revoked(format!("first frame missing: {}", error.code()));
            let cleanup = grant.release_own_ui().await;
            Err(McpError::invalid_request(
                format!(
                    "dedicated UI did not publish an initial {cols}x{rows} frame ({})",
                    error.code()
                ),
                Some(json!({
                    "error_type": "ui_attach_timeout",
                    "handle_id": grant.handle_id,
                    "cleanup": cleanup,
                })),
            ))
        }
    }
}

async fn observe_grant(
    server: &NeovimMcpServer,
    grant: &Arc<LiveGrant>,
    req: &LiveUiRequest,
) -> Result<(Value, Vec<String>, bool), McpError> {
    verify_active(server, grant, true, false)
        .await
        .map_err(LiveDenied::into_mcp)?;
    if !grant.has(LivePermission::Observe) {
        return Err(LiveDenied::new(
            "permission_denied",
            "this live authorization does not include the observe permission",
        )
        .into_mcp());
    }
    if !grant.attached.load(Ordering::SeqCst) {
        return Err(
            LiveDenied::new("not_attached", "call action=attach before observing frames")
                .into_mcp(),
        );
    }
    let cursor = req.cursor.unwrap_or(0);
    let frame_id = req.frame_id.clone();
    let max_bytes = req.max_bytes.or(Some(MAX_TEXT_BYTES));
    let page = grant
        .runtime
        .page(frame_id.as_deref(), cursor, req.limit, max_bytes)
        .map_err(|error| {
            McpError::invalid_request(
                error.message(),
                Some(json!({ "error_type": error.code(), "message": error.message() })),
            )
        })?;
    let mut data = page;
    if let Some(map) = data.as_object_mut() {
        map.insert("handle_id".to_string(), json!(grant.handle_id));
        map.insert("permissions".to_string(), json!(grant.permission_names()));
        map.insert("text_source".to_string(), json!("independent grid"));
    }
    Ok((data, Vec::new(), true))
}

async fn wait_grant(
    server: &NeovimMcpServer,
    grant: &Arc<LiveGrant>,
    req: &LiveUiRequest,
) -> Result<(Value, Vec<String>, bool), McpError> {
    verify_active(server, grant, true, false)
        .await
        .map_err(LiveDenied::into_mcp)?;
    if !grant.has(LivePermission::Observe) {
        return Err(LiveDenied::new(
            "permission_denied",
            "this live authorization does not include the observe permission",
        )
        .into_mcp());
    }
    if !grant.attached.load(Ordering::SeqCst) {
        return Err(LiveDenied::new(
            "not_attached",
            "call action=attach before waiting on frames",
        )
        .into_mcp());
    }
    let condition_raw = req.condition.as_deref().unwrap_or("text_present");
    let condition = parse_condition(condition_raw).ok_or_else(|| {
        LiveDenied::new(
            "invalid_condition",
            format!("unknown wait condition: {condition_raw}"),
        )
        .into_mcp()
    })?;
    if matches!(
        condition,
        WaitCondition::TextPresent | WaitCondition::TextAbsent
    ) && req.text.as_deref().is_none_or(str::is_empty)
    {
        return Err(LiveDenied::new("empty_text", "text condition must not be empty").into_mcp());
    }
    let since_frame = match &req.since {
        Some(frame_id) => Some(grant.runtime.get(frame_id).map_err(|error| {
            McpError::invalid_request(
                error.message(),
                Some(json!({ "error_type": error.code(), "message": error.message() })),
            )
        })?),
        None => None,
    };
    let wait_ms = req.timeout_ms.unwrap_or(5_000).clamp(1, 120_000);
    let idle_ms = req.idle_ms.unwrap_or(if condition == WaitCondition::Idle {
        wait_ms.min(250)
    } else {
        0
    });
    let watcher = {
        let server = server.clone();
        let grant = Arc::clone(grant);
        let stop = Arc::new(AtomicBool::new(false));
        let stop_flag = Arc::clone(&stop);
        let task = tokio::spawn(async move {
            loop {
                if stop_flag.load(Ordering::SeqCst) {
                    break;
                }
                if let Err(denied) = verify_active(&server, &grant, true, false).await {
                    if denied.code == "authorization_revoked" {
                        let _ = grant.release_own_ui().await;
                    }
                    break;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        });
        (task, stop)
    };
    let event = grant
        .runtime
        .wait_for_condition(condition, req.text.clone(), since_frame, wait_ms, idle_ms)
        .await;
    watcher.1.store(true, Ordering::SeqCst);
    watcher.0.abort();
    // Re-verify before delivering any wait result; a grant revoked while the
    // result was being produced must surface only as an authorization error.
    verify_active(server, grant, true, false)
        .await
        .map_err(LiveDenied::into_mcp)?;
    match event {
        WaitEvent::Matched { frame, elapsed_ms } => {
            let page = frame.page_json(0, None, MAX_TEXT_BYTES, None);
            Ok((
                json!({
                    "handle_id": grant.handle_id,
                    "matched": true,
                    "condition": condition.as_str(),
                    "matched_frame": page,
                    "matched_frame_id": frame.frame_id,
                    "frame_id": frame.frame_id,
                    "seq": frame.seq,
                    "elapsed_ms": elapsed_ms,
                    "source": "observed",
                }),
                Vec::new(),
                true,
            ))
        }
        WaitEvent::Timeout {
            condition,
            elapsed_ms,
            last_frame,
        } => Err(McpError::internal_error(
            format!(
                "live screen wait for {} timed out after {wait_ms} ms",
                condition.as_str()
            ),
            Some(json!({
                "error_type": "wait_timeout",
                "handle_id": grant.handle_id,
                "matched": false,
                "condition": condition.as_str(),
                "elapsed_ms": elapsed_ms,
                "last_frame": last_frame.as_ref().map(|frame| frame.summary_json()),
                "last_frame_id": last_frame.as_ref().map(|frame| frame.frame_id.clone()),
                "resync_required": false,
                "source": "observed",
            })),
        )),
        WaitEvent::ResyncRequired {
            condition,
            last_frame,
            reason,
        } => Err(McpError::internal_error(
            format!("live screen wait lost synchronisation: {reason}"),
            Some(json!({
                "error_type": "resync_required",
                "handle_id": grant.handle_id,
                "matched": false,
                "condition": condition.as_str(),
                "reason": reason,
                "last_frame": last_frame.as_ref().map(|frame| frame.summary_json()),
                "resync_required": true,
            })),
        )),
        WaitEvent::SourceLost {
            condition,
            last_frame,
            reason,
        } => Err(McpError::internal_error(
            format!("live screen observation source was lost: {reason}"),
            Some(json!({
                "error_type": "source_lost",
                "handle_id": grant.handle_id,
                "matched": false,
                "condition": condition.as_str(),
                "reason": reason,
                "last_frame": last_frame.as_ref().map(|frame| frame.summary_json()),
                "resync_required": true,
            })),
        )),
        WaitEvent::Cancelled {
            condition,
            last_frame,
        } => {
            // If a local revoke or expiry caused cancellation, verify_active
            // above already returned the dedicated authorization error.
            Err(McpError::invalid_request(
                "live screen wait was cancelled",
                Some(json!({
                    "error_type": "wait_cancelled",
                    "handle_id": grant.handle_id,
                    "matched": false,
                    "condition": condition.as_str(),
                    "last_frame": last_frame.as_ref().map(|frame| frame.summary_json()),
                })),
            ))
        }
        WaitEvent::Continue => Err(McpError::internal_error(
            "live screen wait ended without a terminal state",
            Some(json!({ "error_type": "incomplete_wait" })),
        )),
        WaitEvent::Error(error) => Err(McpError::invalid_request(
            error.message(),
            Some(json!({ "error_type": error.code(), "message": error.message() })),
        )),
    }
}

async fn diff_grant(
    server: &NeovimMcpServer,
    grant: &Arc<LiveGrant>,
    req: &LiveUiRequest,
) -> Result<(Value, Vec<String>, bool), McpError> {
    verify_active(server, grant, true, false)
        .await
        .map_err(LiveDenied::into_mcp)?;
    if !grant.has(LivePermission::Observe) {
        return Err(LiveDenied::new(
            "permission_denied",
            "this live authorization does not include the observe permission",
        )
        .into_mcp());
    }
    if !grant.attached.load(Ordering::SeqCst) {
        return Err(
            LiveDenied::new("not_attached", "call action=attach before diffing frames").into_mcp(),
        );
    }
    let base = req
        .base
        .as_deref()
        .ok_or_else(|| LiveDenied::new("invalid_params", "base frame is required").into_mcp())?;
    let diff = grant
        .runtime
        .diff(base, req.target_frame.as_deref())
        .map_err(|error| {
            McpError::invalid_request(
                error.message(),
                Some(json!({ "error_type": error.code(), "message": error.message() })),
            )
        })?;
    let mut data = diff.to_json();
    if let Some(map) = data.as_object_mut() {
        map.insert("handle_id".to_string(), json!(grant.handle_id));
    }
    Ok((data, Vec::new(), true))
}

async fn live_floats_probe(
    _server: &NeovimMcpServer,
    grant: &Arc<LiveGrant>,
    timeout_limit: Duration,
) -> Result<Value, McpError> {
    let params = json!({ "op": "floats" });
    let encoded = serde_json::to_string(&params)
        .map_err(|error| McpError::internal_error(error.to_string(), None))?;
    let raw = grant
        .dedicated
        .execute_lua_bounded(
            crate::server::debug::LUA_OBSERVE,
            vec![rmpv::Value::from(encoded)],
            timeout_limit,
        )
        .await
        .map_err(|error| LiveDenied::new("target_rpc_failed", error).into_mcp())?;
    let value = convert_nvim_value_to_json(raw)
        .map_err(|error| McpError::internal_error(error.to_string(), None))?;
    if let Some(error) = value.get("error") {
        return Err(McpError::invalid_request(
            error
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("float probe failed")
                .to_string(),
            Some(json!({ "error_type": "float_probe_failed" })),
        ));
    }
    Ok(value.get("data").cloned().unwrap_or(Value::Null))
}

async fn assert_grant(
    server: &NeovimMcpServer,
    grant: &Arc<LiveGrant>,
    req: &LiveUiRequest,
) -> Result<(Value, Vec<String>, bool), McpError> {
    let _ = req.action;
    verify_active(server, grant, true, false)
        .await
        .map_err(LiveDenied::into_mcp)?;
    if !grant.has(LivePermission::Observe) {
        return Err(LiveDenied::new(
            "permission_denied",
            "this live authorization does not include the observe permission",
        )
        .into_mcp());
    }
    if !grant.attached.load(Ordering::SeqCst) {
        return Err(LiveDenied::new(
            "not_attached",
            "call action=attach before asserting on frames",
        )
        .into_mcp());
    }
    let op = req.op.unwrap_or(super::replay::AssertOp::Eq);
    let frame = match &req.frame_id {
        Some(frame_id) => Some(grant.runtime.get(frame_id).map_err(|error| {
            McpError::invalid_request(
                error.message(),
                Some(json!({ "error_type": error.code(), "message": error.message() })),
            )
        })?),
        None => grant.runtime.latest().ok(),
    };
    let needs_floats = req.float_path.is_some()
        || req.window.is_some()
        || req.float_visible.is_some()
        || req.count.is_some()
        || req.relative.is_some()
        || req.anchor.is_some()
        || req.row.is_some()
        || req.width.is_some()
        || req.height.is_some()
        || req.border.is_some()
        || req.path.as_deref().is_some_and(|path| {
            let first = path
                .replace('[', ".")
                .split('.')
                .next()
                .unwrap_or("")
                .to_string();
            matches!(
                first.as_str(),
                "floats" | "windows" | "count" | "visible_count"
            )
        });
    let mut evidence = frame
        .as_ref()
        .map(|frame| frame.page_json(0, None, MAX_TEXT_BYTES, None))
        .unwrap_or_else(|| json!({}));
    let mut seq_before = None;
    let mut seq_after = None;
    if let Some(query) = &req.query {
        let (lua, op) = super::replay::probe_source(&query.probe).ok_or_else(|| {
            McpError::invalid_params(
                format!("unknown probe '{}'", query.probe),
                Some(json!({ "error_type": "unknown_probe" })),
            )
        })?;
        let mut params = query.params.clone();
        if !params.is_object() {
            params = json!({});
        }
        params["op"] = json!(op);
        let encoded = serde_json::to_string(&params)
            .map_err(|error| McpError::internal_error(error.to_string(), None))?;
        let raw = grant
            .dedicated
            .execute_lua_bounded(
                lua,
                vec![rmpv::Value::from(encoded)],
                Duration::from_secs(2),
            )
            .await
            .map_err(|message| LiveDenied::new("target_rpc_failed", message).into_mcp())?;
        let value = convert_nvim_value_to_json(raw)
            .map_err(|error| McpError::internal_error(error.to_string(), None))?;
        if let Some(error) = value.get("error") {
            return Err(McpError::invalid_request(
                error
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("query probe failed")
                    .to_string(),
                Some(json!({ "error_type": "query_probe_failed", "probe": query.probe })),
            ));
        }
        let data = value.get("data").cloned().unwrap_or(Value::Null);
        if let Some(map) = evidence.as_object_mut() {
            map.insert(query.probe.clone(), data.clone());
            if let Some(probe_map) = data.as_object() {
                for (key, value) in probe_map {
                    map.entry(key.clone()).or_insert_with(|| value.clone());
                }
            }
        }
    }
    if needs_floats {
        let mut probe = None;
        for attempt in 0..=1 {
            let before = grant.runtime.latest().ok();
            seq_before = before.as_ref().map(|frame| frame.seq);
            let value = live_floats_probe(server, grant, Duration::from_secs(2)).await?;
            let after = grant.runtime.latest().ok();
            seq_after = after.as_ref().map(|frame| frame.seq);
            if before.as_ref().map(|f| f.seq) == after.as_ref().map(|f| f.seq)
                && before.as_ref().map(|f| f.generation) == after.as_ref().map(|f| f.generation)
            {
                probe = Some(value);
                break;
            }
            if attempt == 1 {
                return Err(McpError::invalid_request(
                    "screen changed while the live float probe was running, even after one retry",
                    Some(json!({
                        "error_type": "inconsistent_observation",
                        "handle_id": grant.handle_id,
                        "frame_seq_before": seq_before,
                        "frame_seq_after": seq_after,
                        "retries": attempt,
                    })),
                ));
            }
        }
        if let Some(map) = evidence.as_object_mut()
            && let Some(Value::Object(probe)) = probe
        {
            for (key, value) in probe {
                map.insert(key, value);
            }
            map.insert(
                "observation".to_string(),
                json!({
                    "frame_seq_before": seq_before,
                    "frame_seq_after": seq_after,
                    "retries": 0,
                    "stable": true,
                }),
            );
        }
    }

    let matched = if let Some(path) = &req.path {
        let expected = req
            .value
            .clone()
            .or_else(|| req.text.clone().map(Value::String))
            .ok_or_else(|| {
                LiveDenied::new("invalid_params", "path assertion needs value or text").into_mcp()
            })?;
        let actual = if (req.float_path.is_some() || req.window.is_some())
            && !path.starts_with("floats")
            && !path.starts_with("windows")
        {
            let target = live_select_float(&evidence, req);
            target.and_then(|target| super::replay::extract_path(&target, path))
        } else {
            super::replay::extract_path(&evidence, path)
        };
        check_live_compare(
            grant, op, actual, expected, &evidence, seq_before, seq_after,
        )?
    } else if let Some(text) = &req.text {
        if req.float_path.is_some() || req.window.is_some() {
            let target = live_select_float(&evidence, req).ok_or_else(|| {
                McpError::invalid_request(
                    "no matching floating window",
                    Some(json!({
                        "error_type": "screen_assertion_failed",
                        "handle_id": grant.handle_id,
                        "actual": Value::Null,
                        "expected": text,
                        "source": "observed",
                    })),
                )
            })?;
            let visible = !target
                .get("fully_occluded")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let visible_text = target
                .get("visible_text")
                .and_then(Value::as_str)
                .or_else(|| target.get("text").and_then(Value::as_str))
                .unwrap_or("");
            let actual = Value::Bool(visible && visible_text.contains(text.as_str()));
            let expected = Value::Bool(req.value.as_ref().and_then(Value::as_bool).unwrap_or(true));
            check_live_compare(
                grant,
                op,
                Some(actual),
                expected,
                &evidence,
                seq_before,
                seq_after,
            )?
        } else if let Some(condition) = &req.condition {
            let Some(condition) = parse_condition(condition) else {
                return Err(LiveDenied::new(
                    "invalid_condition",
                    format!("unknown assert condition: {condition}"),
                )
                .into_mcp());
            };
            let holds = frame.as_ref().is_some_and(|frame| match condition {
                WaitCondition::TextPresent => frame.contains_text(text),
                WaitCondition::TextAbsent => !frame.contains_text(text),
                _ => false,
            });
            let actual = Value::Bool(holds);
            let expected = Value::Bool(req.value.as_ref().and_then(Value::as_bool).unwrap_or(true));
            check_live_compare(
                grant,
                op,
                Some(actual),
                expected,
                &evidence,
                seq_before,
                seq_after,
            )?
        } else {
            let actual = Value::Bool(
                frame
                    .as_ref()
                    .is_some_and(|frame| frame.contains_text(text)),
            );
            let expected = Value::Bool(req.value.as_ref().and_then(Value::as_bool).unwrap_or(true));
            check_live_compare(
                grant,
                op,
                Some(actual),
                expected,
                &evidence,
                seq_before,
                seq_after,
            )?
        }
    } else if let Some(line) = req.line {
        let Some(frame) = &frame else {
            return Err(LiveDenied::new("no_frame", "no live frame is available").into_mcp());
        };
        let expected = req
            .value
            .clone()
            .or_else(|| req.text.clone().map(Value::String))
            .ok_or_else(|| {
                LiveDenied::new("invalid_params", "line assertion needs value or text").into_mcp()
            })?;
        let actual = if let Some(col) = req.col {
            frame
                .cell_at(line, col)
                .map(|cell| Value::String(cell.text.clone()))
                .unwrap_or(Value::Null)
        } else {
            frame
                .lines
                .get(line)
                .map(|line| Value::String(line.clone()))
                .unwrap_or(Value::Null)
        };
        check_live_compare(
            grant,
            op,
            Some(actual),
            expected,
            &evidence,
            seq_before,
            seq_after,
        )?
    } else if let Some(mode) = &req.mode {
        let actual = frame
            .as_ref()
            .map(|frame| Value::String(frame.mode.clone()))
            .unwrap_or(Value::Null);
        check_live_compare(
            grant,
            op,
            Some(actual),
            Value::String(mode.as_str().to_string()),
            &evidence,
            seq_before,
            seq_after,
        )?
    } else if req.cursor_row.is_some() || req.cursor_col.is_some() {
        let actual = frame.as_ref().map(|frame| {
            let mut cursor = serde_json::Map::new();
            if req.cursor_row.is_some() {
                cursor.insert("row".to_string(), json!(frame.cursor.row));
            }
            if req.cursor_col.is_some() {
                cursor.insert("col".to_string(), json!(frame.cursor.col));
            }
            Value::Object(cursor)
        });
        let expected = json!({
            "row": req.cursor_row,
            "col": req.cursor_col,
        });
        let expected = match expected {
            Value::Object(mut map) => {
                if req.cursor_row.is_none() {
                    map.remove("row");
                }
                if req.cursor_col.is_none() {
                    map.remove("col");
                }
                Value::Object(map)
            }
            other => other,
        };
        check_live_compare(
            grant, op, actual, expected, &evidence, seq_before, seq_after,
        )?
    } else if let Some(condition_raw) = &req.condition {
        let Some(condition) = parse_condition(condition_raw) else {
            return Err(LiveDenied::new(
                "invalid_condition",
                format!("unknown assert condition: {condition_raw}"),
            )
            .into_mcp());
        };
        let needle = req.text.as_deref().unwrap_or("");
        let holds = match condition {
            WaitCondition::TextPresent => frame.as_ref().is_some_and(|f| f.contains_text(needle)),
            WaitCondition::TextAbsent => frame.as_ref().is_some_and(|f| !f.contains_text(needle)),
            _ => false,
        };
        let actual = Value::Bool(holds);
        let expected = Value::Bool(req.value.as_ref().and_then(Value::as_bool).unwrap_or(true));
        check_live_compare(
            grant,
            op,
            Some(actual),
            expected,
            &evidence,
            seq_before,
            seq_after,
        )?
    } else if req.float_path.is_some() || req.window.is_some() {
        let Some(target) = live_select_float(&evidence, req) else {
            return Err(McpError::invalid_request(
                "no matching floating window",
                Some(json!({
                    "error_type": "screen_assertion_failed",
                    "handle_id": grant.handle_id,
                    "actual": Value::Null,
                    "expected": req.value,
                    "source": "observed",
                })),
            ));
        };
        if req.float_visible.is_some() {
            let actual = Value::Bool(
                target
                    .get("visible")
                    .and_then(Value::as_bool)
                    .unwrap_or(false)
                    && !target
                        .get("fully_occluded")
                        .and_then(Value::as_bool)
                        .unwrap_or(false),
            );
            let expected = Value::Bool(
                req.value
                    .as_ref()
                    .and_then(Value::as_bool)
                    .or(req.float_visible)
                    .unwrap_or(true),
            );
            check_live_compare(
                grant,
                op,
                Some(actual),
                expected,
                &evidence,
                seq_before,
                seq_after,
            )?
        } else {
            let expected = req.value.clone().unwrap_or(Value::Null);
            check_live_compare(
                grant,
                op,
                Some(target),
                expected,
                &evidence,
                seq_before,
                seq_after,
            )?
        }
    } else {
        return Err(LiveDenied::new(
            "invalid_params",
            "assert needs path, text, condition, line/col, mode, cursor or float path",
        )
        .into_mcp());
    };

    let data = json!({
        "handle_id": grant.handle_id,
        "matched": true,
        "actual": matched.0,
        "expected": matched.1,
        "frame_id": frame.as_ref().map(|frame| frame.frame_id.clone()),
        "seq": frame.as_ref().map(|frame| frame.seq),
        "source": "observed",
        "evidence_source": if needs_floats { "frame+float_probe" } else { "frame" },
        "observation": {
            "frame_seq_before": seq_before,
            "frame_seq_after": seq_after,
            "retries": 0,
            "stable": true,
        },
    });
    Ok((data, Vec::new(), true))
}

fn live_select_float(evidence: &Value, req: &LiveUiRequest) -> Option<Value> {
    let floats = evidence.get("floats").and_then(Value::as_array)?;
    if let Some(window) = req.window {
        return floats
            .iter()
            .find(|item| item.get("win").and_then(Value::as_i64) == Some(window))
            .cloned();
    }
    if let Some(path) = &req.float_path {
        let trimmed = path.trim();
        if let Ok(window) = trimmed.parse::<i64>() {
            return floats
                .iter()
                .find(|item| item.get("win").and_then(Value::as_i64) == Some(window))
                .cloned();
        }
        let first = super::replay::extract_path(evidence, trimmed);
        match first {
            Some(Value::Object(ref map)) if map.contains_key("win") => {
                Some(Value::Object(map.clone()))
            }
            Some(other) => Some(other),
            None => {
                if floats.len() == 1 {
                    floats.first().cloned()
                } else {
                    None
                }
            }
        }
    } else if floats.len() == 1 {
        floats.first().cloned()
    } else {
        None
    }
}

fn check_live_compare(
    grant: &Arc<LiveGrant>,
    op: super::replay::AssertOp,
    actual: Option<Value>,
    expected: Value,
    evidence: &Value,
    seq_before: Option<u64>,
    seq_after: Option<u64>,
) -> Result<(Value, Value), McpError> {
    let actual_value = actual.clone().unwrap_or(Value::Null);
    if let Err(reason) = super::replay::compare(op, Some(&actual_value), Some(&expected)) {
        return Err(McpError::invalid_request(
            format!("live screen assertion failed: {reason}"),
            Some(json!({
                "error_type": "screen_assertion_failed",
                "handle_id": grant.handle_id,
                "matched": false,
                "actual": actual_value,
                "expected": expected,
                "source": "observed",
                "observation": {
                    "frame_seq_before": seq_before,
                    "frame_seq_after": seq_after,
                    "stable": true,
                },
                "frame_id": evidence.get("frame_id").cloned().unwrap_or(Value::Null),
            })),
        ));
    }
    Ok((actual_value, expected))
}

async fn input_grant(
    server: &NeovimMcpServer,
    grant: &Arc<LiveGrant>,
    req: &LiveUiRequest,
) -> Result<(Value, Vec<String>, bool), McpError> {
    verify_active(server, grant, true, true)
        .await
        .map_err(LiveDenied::into_mcp)?;
    if !grant.has(LivePermission::Input) {
        return Err(LiveDenied::new(
            "permission_denied",
            "this live authorization only allows observation, not input",
        )
        .into_mcp());
    }
    let keys = req.keys.clone().ok_or_else(|| {
        LiveDenied::new("invalid_params", "keys is required for input").into_mcp()
    })?;
    let mode = req.mode.unwrap_or(KeyInputMode::Input);
    if !matches!(mode, KeyInputMode::Insert)
        && let Err(message) = super::replay::validate_keys(&keys)
    {
        return Err(LiveDenied::new("invalid_keys", message).into_mcp());
    }
    // Serialize input and recheck authorization immediately before sending;
    // queued input after a revoke is never sent.
    let _gate = grant.input_gate.lock().await;
    verify_active(server, grant, true, true)
        .await
        .map_err(LiveDenied::into_mcp)?;
    if !grant.has(LivePermission::Input) {
        return Err(LiveDenied::new(
            "permission_denied",
            "this live authorization does not include input permission",
        )
        .into_mcp());
    }
    let params = json!({ "mode": mode.as_str(), "keys": keys });
    let encoded = serde_json::to_string(&params)
        .map_err(|error| McpError::internal_error(error.to_string(), None))?;
    let send_result = timeout(
        Duration::from_secs(3),
        grant.dedicated.execute_lua_bounded(
            LIVE_KEYS_LUA,
            vec![rmpv::Value::from(encoded)],
            Duration::from_secs(3),
        ),
    )
    .await;
    let sent_at = now_rfc3339();
    match send_result {
        Ok(Ok(raw)) => {
            let value = convert_nvim_value_to_json(raw)
                .map_err(|error| McpError::internal_error(error.to_string(), None))?;
            if let Some(error) = value.get("error") {
                let code = error
                    .get("code")
                    .and_then(Value::as_str)
                    .unwrap_or("invalid_keys");
                let message = error
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("key input failed");
                return Err(McpError::invalid_request(
                    message.to_string(),
                    Some(json!({
                        "error_type": code,
                        "handle_id": grant.handle_id,
                        "sent": false,
                        "auto_retry": false,
                    })),
                ));
            }
            let receipt = value.get("data").cloned().unwrap_or(Value::Null);
            Ok((
                json!({
                    "handle_id": grant.handle_id,
                    "accepted": true,
                    "status": "sent",
                    "sent": keys,
                    "receipt": receipt,
                    "sent_at": sent_at,
                    "auto_retry": false,
                    "target": grant.connection_id,
                }),
                Vec::new(),
                false,
            ))
        }
        Ok(Err(error)) => Err(McpError::internal_error(
            format!("key input outcome is unknown: {error}"),
            Some(json!({
                "error_type": "input_outcome_unknown",
                "handle_id": grant.handle_id,
                "status": "uncertain",
                "auto_retry": false,
                "message": error.to_string(),
            })),
        )),
        Err(_) => Err(McpError::internal_error(
            "key input outcome is unknown: no response arrived; the input was not retried",
            Some(json!({
                "error_type": "input_outcome_unknown",
                "handle_id": grant.handle_id,
                "status": "uncertain",
                "auto_retry": false,
            })),
        )),
    }
}
