use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rmcp::{
    ErrorData as McpError, Peer, RoleServer,
    model::{ResourceUpdatedNotificationParam, SubscribeRequestParams, UnsubscribeRequestParams},
    service::RequestContext,
};
use rmpv::Value as RmpValue;
use serde_json::{Value, json};
use tokio::sync::{Notify, broadcast, watch};
use tokio::task::JoinHandle;
use tokio::time::timeout;

use crate::neovim::client::{NeovimClientTrait, NeovimEvent};
use crate::neovim::ui::grid::Frame;
use crate::neovim::ui::{HistoryError, UiRuntime};
use crate::server::core::SharedNeovimClient;
use crate::server::debug::sandbox::UiBackend;
use crate::server::debug::terminal::TerminalHandle;

const EVENTS_LUA: &str = include_str!("../neovim/lua/events.lua");
const POLL_INTERVAL: Duration = Duration::from_millis(750);
const POLL_TIMEOUT: Duration = Duration::from_millis(800);
const CLEANUP_TIMEOUT: Duration = Duration::from_millis(600);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ResourceKind {
    Session,
    Buffers,
    Diagnostics,
    Quickfix,
    Selection,
}

impl ResourceKind {
    pub const ALL: [ResourceKind; 5] = [
        ResourceKind::Session,
        ResourceKind::Buffers,
        ResourceKind::Diagnostics,
        ResourceKind::Quickfix,
        ResourceKind::Selection,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            ResourceKind::Session => "session",
            ResourceKind::Buffers => "buffers",
            ResourceKind::Diagnostics => "diagnostics",
            ResourceKind::Quickfix => "quickfix",
            ResourceKind::Selection => "selection",
        }
    }

    pub fn uri(self, connection_id: &str) -> String {
        format!("nvim-{}://{connection_id}", self.as_str())
    }

    pub fn description(self) -> &'static str {
        match self {
            ResourceKind::Session => {
                "Versioned session snapshot: current buffer, window, cursor, mode and selection"
            }
            ResourceKind::Buffers => {
                "Loaded and listed buffers with identity and modification state"
            }
            ResourceKind::Diagnostics => "Diagnostics counts and bounded items across buffers",
            ResourceKind::Quickfix => "Current Quickfix list metadata and bounded items",
            ResourceKind::Selection => "Active visual selection or an explicit inactive result",
        }
    }

    pub fn parse_uri(uri: &str) -> Option<(ResourceKind, String)> {
        for kind in ResourceKind::ALL {
            let prefix = format!("nvim-{}://", kind.as_str());
            if let Some(rest) = uri.strip_prefix(&prefix)
                && !rest.is_empty()
                && !rest.contains('/')
                && !rest.contains('?')
                && !rest.contains('#')
                && !rest.chars().any(char::is_whitespace)
            {
                return Some((kind, rest.to_string()));
            }
        }
        None
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SandboxResourceKind {
    Screen,
    Frame(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SandboxResourceUri {
    pub experiment_id: String,
    pub kind: SandboxResourceKind,
}

/// Percent-encode one URI path segment; unreserved characters stay verbatim.
pub fn encode_segment(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.as_bytes() {
        if byte.is_ascii_alphanumeric() || matches!(*byte, b'-' | b'.' | b'_' | b'~') {
            out.push(*byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

pub fn sandbox_screen_uri(experiment_id: &str) -> String {
    format!("nvim://sandbox/{}/screen", encode_segment(experiment_id))
}

#[allow(dead_code)]
pub fn sandbox_frame_uri(experiment_id: &str, frame_id: &str) -> String {
    format!(
        "nvim://sandbox/{}/frames/{}",
        encode_segment(experiment_id),
        encode_segment(frame_id)
    )
}

fn decode_segment(raw: &str) -> Result<String, String> {
    if raw.is_empty() {
        return Err("empty path segment".to_string());
    }
    let bytes = raw.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0usize;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            if index + 2 >= bytes.len() {
                return Err("truncated percent escape".to_string());
            }
            let hi = (bytes[index + 1] as char).to_digit(16);
            let lo = (bytes[index + 2] as char).to_digit(16);
            let (Some(hi), Some(lo)) = (hi, lo) else {
                return Err("invalid percent escape".to_string());
            };
            decoded.push(((hi << 4) | lo) as u8);
            index += 3;
        } else {
            decoded.push(bytes[index]);
            index += 1;
        }
    }
    let text = String::from_utf8(decoded).map_err(|_| "segment is not UTF-8".to_string())?;
    if text.contains('%')
        || text.contains('/')
        || text.contains('\\')
        || text.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return Err("segment contains a forbidden character after one decode".to_string());
    }
    Ok(text)
}

/// Parse a sandbox screen/frame resource URI. Path segments are decoded
/// exactly once; extra segments, malformed escapes and double-encoded
/// segments are rejected.
pub fn parse_sandbox_uri(uri: &str) -> Result<SandboxResourceUri, String> {
    let Some(rest) = uri.strip_prefix("nvim://sandbox/") else {
        return Err("not a sandbox resource URI".to_string());
    };
    if rest.is_empty()
        || rest.contains('?')
        || rest.contains('#')
        || rest.chars().any(char::is_whitespace)
    {
        return Err("malformed sandbox resource URI".to_string());
    }
    let segments: Vec<&str> = rest.split('/').collect();
    let (id_segment, kind_segments) = match segments.as_slice() {
        [id, kind] => (*id, vec![*kind]),
        [id, frames, frame_id] => (*id, vec![*frames, *frame_id]),
        _ => return Err("unexpected path segment count".to_string()),
    };
    if segments.iter().any(|segment| segment.is_empty()) {
        return Err("empty path segment".to_string());
    }
    let experiment_id = decode_segment(id_segment)?;
    let kind = match kind_segments.as_slice() {
        [screen] if *screen == "screen" => SandboxResourceKind::Screen,
        [frames, frame_id] if *frames == "frames" => {
            SandboxResourceKind::Frame(decode_segment(frame_id)?)
        }
        _ => return Err("unknown sandbox resource path".to_string()),
    };
    Ok(SandboxResourceUri {
        experiment_id,
        kind,
    })
}

struct SubscriptionRecord {
    connection_id: String,
    generation: u64,
    kind: ResourceKind,
    cancel: watch::Sender<bool>,
    force: Arc<Notify>,
    handle: JoinHandle<()>,
}

#[derive(Clone, Default)]
pub struct SubscriptionManager {
    inner: Arc<SubscriptionsInner>,
}

#[derive(Default)]
struct SubscriptionsInner {
    entries: Mutex<HashMap<String, SubscriptionRecord>>,
}

impl Drop for SubscriptionsInner {
    fn drop(&mut self) {
        let entries = self
            .entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        for record in entries.values() {
            let _ = record.cancel.send(true);
            record.handle.abort();
        }
    }
}

async fn call_events_lua(
    client: &dyn NeovimClientTrait,
    params: Value,
    bound: Option<Duration>,
) -> Result<Value, McpError> {
    let args = vec![RmpValue::from(params.to_string())];
    let result = match bound {
        Some(limit) => client.execute_lua_bounded(EVENTS_LUA, args, limit).await,
        None => client.execute_lua_with_args(EVENTS_LUA, args).await,
    }
    .map_err(McpError::from)?;
    let raw = result.as_str().ok_or_else(|| {
        McpError::internal_error("Invalid event Lua result format".to_string(), None)
    })?;
    let envelope: Value = serde_json::from_str(raw).map_err(|error| {
        McpError::internal_error(format!("Failed to parse event result: {error}"), None)
    })?;
    if envelope.get("ok").and_then(Value::as_bool) == Some(true) {
        return Ok(envelope.get("result").cloned().unwrap_or(Value::Null));
    }
    let error = envelope.get("error").cloned().unwrap_or(Value::Null);
    let code = error
        .get("code")
        .and_then(Value::as_str)
        .unwrap_or("internal_error");
    let message = error
        .get("message")
        .and_then(Value::as_str)
        .unwrap_or("event operation failed");
    if matches!(code, "invalid_params" | "invalid_channel") {
        Err(McpError::invalid_params(
            message.to_string(),
            Some(json!({ "error_type": code })),
        ))
    } else {
        Err(McpError::internal_error(
            message.to_string(),
            Some(json!({ "error_type": code })),
        ))
    }
}

pub async fn read_resource(
    client: &dyn NeovimClientTrait,
    kind: ResourceKind,
) -> Result<Value, McpError> {
    call_events_lua(client, json!({ "op": "read", "kind": kind.as_str() }), None).await
}

async fn poll_signature(client: &SharedNeovimClient, kind: ResourceKind) -> Option<String> {
    let channel = client.channel_id()?;
    let result = call_events_lua(
        client.as_ref(),
        json!({
            "op": "poll",
            "kinds": [kind.as_str()],
            "channel": channel
        }),
        Some(POLL_TIMEOUT),
    )
    .await
    .ok()?;
    result
        .get("signatures")
        .and_then(|value| value.get(kind.as_str()))
        .and_then(Value::as_str)
        .map(str::to_string)
}

fn event_matches(event: &NeovimEvent, channel: u64, kind: ResourceKind) -> Option<String> {
    if event.name != "nvim_mcp_event" {
        return None;
    }
    let payload = event.args.first()?.as_str()?;
    let value: Value = serde_json::from_str(payload).ok()?;
    if value.get("channel").and_then(Value::as_u64) != Some(channel) {
        return None;
    }
    if value.get("kind").and_then(Value::as_str) != Some(kind.as_str()) {
        return None;
    }
    value
        .get("signature")
        .and_then(Value::as_str)
        .map(str::to_string)
}

#[allow(clippy::too_many_arguments)]
async fn run_subscription_task(
    client: SharedNeovimClient,
    kind: ResourceKind,
    channel: u64,
    uri: String,
    peer: Peer<RoleServer>,
    mut receiver: broadcast::Receiver<NeovimEvent>,
    mut cancel: watch::Receiver<bool>,
    force: Arc<Notify>,
    initial_signature: String,
) {
    let mut last_signature = initial_signature.clone();
    let mut latest = initial_signature;
    let mut ticker = tokio::time::interval(POLL_INTERVAL);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    ticker.tick().await;
    let mut pending = false;
    loop {
        if *cancel.borrow() {
            break;
        }
        tokio::select! {
            changed = cancel.changed() => {
                if changed.is_err() || *cancel.borrow() {
                    break;
                }
            }
            event = receiver.recv() => {
                match event {
                    Ok(event) => {
                        if let Some(signature) = event_matches(&event, channel, kind)
                            && signature != latest
                        {
                            latest = signature;
                            pending = true;
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => {
                        if let Some(signature) = poll_signature(&client, kind).await {
                            latest = signature;
                            pending = true;
                        }
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
            _ = force.notified() => {
                if let Some(signature) = poll_signature(&client, kind).await
                    && signature != latest
                {
                    latest = signature;
                    pending = true;
                }
            }
            _ = ticker.tick() => {
                if let Some(signature) = poll_signature(&client, kind).await {
                    if signature != latest {
                        latest = signature;
                        pending = true;
                    }
                } else if !client.is_alive() {
                    break;
                }
            }
        }
        if pending {
            loop {
                match receiver.try_recv() {
                    Ok(event) => {
                        if let Some(signature) = event_matches(&event, channel, kind)
                            && signature != latest
                        {
                            latest = signature;
                        }
                    }
                    Err(broadcast::error::TryRecvError::Empty) => break,
                    Err(broadcast::error::TryRecvError::Lagged(_)) => {
                        if let Some(signature) = poll_signature(&client, kind).await {
                            latest = signature;
                        }
                    }
                    Err(broadcast::error::TryRecvError::Closed) => break,
                }
            }
            pending = false;
            if latest != last_signature {
                last_signature = latest.clone();
                let notification = ResourceUpdatedNotificationParam { uri: uri.clone() };
                if peer.notify_resource_updated(notification).await.is_err() {
                    break;
                }
            }
        }
    }
}

fn frame_signature(frame: &Frame) -> String {
    let mut hasher = blake3::Hasher::new();
    hasher.update(&frame.width.to_be_bytes());
    hasher.update(&frame.height.to_be_bytes());
    hasher.update(frame.mode.as_bytes());
    hasher.update(&[u8::from(frame.cursor_available)]);
    if frame.cursor_available {
        hasher.update(&frame.cursor.row.to_be_bytes());
        hasher.update(&frame.cursor.col.to_be_bytes());
    }
    for line in &frame.lines {
        hasher.update(&(line.len() as u64).to_be_bytes());
        hasher.update(line.as_bytes());
    }
    for line in &frame.raw_lines {
        hasher.update(&(line.len() as u64).to_be_bytes());
        hasher.update(line.as_bytes());
    }
    hasher.finalize().to_hex().to_string()
}

fn latest_ui_signature(ui: &UiRuntime) -> Result<String, HistoryError> {
    ui.latest().map(|frame| frame_signature(frame.as_ref()))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ScreenWatchError {
    Closed,
    Unavailable,
}

async fn current_screen_signature(
    ui: &UiRuntime,
    terminal: Option<&Arc<TerminalHandle>>,
    backend: UiBackend,
    from_ui_only: bool,
) -> Result<String, ScreenWatchError> {
    if from_ui_only || terminal.is_none() || backend == UiBackend::Persistent {
        return match latest_ui_signature(ui) {
            Ok(signature) => Ok(signature),
            Err(HistoryError::Closed) => Err(ScreenWatchError::Closed),
            Err(_) => Err(ScreenWatchError::Unavailable),
        };
    }
    let terminal = terminal.expect("checked above");
    if backend == UiBackend::Pty
        && let Ok(signature) = latest_ui_signature(ui)
    {
        return Ok(signature);
    }
    match terminal.frame_async(Duration::from_millis(400)).await {
        Ok(frame) => Ok(frame_signature(&frame)),
        Err(message) => {
            if terminal.is_exited()
                || message.to_ascii_lowercase().contains("closed")
                || message.to_ascii_lowercase().contains("identity changed")
            {
                Err(ScreenWatchError::Closed)
            } else {
                Err(ScreenWatchError::Unavailable)
            }
        }
    }
}

async fn run_sandbox_screen_task(
    ui: Arc<UiRuntime>,
    terminal: Option<Arc<TerminalHandle>>,
    backend: UiBackend,
    uri: String,
    peer: Peer<RoleServer>,
    mut cancel: watch::Receiver<bool>,
    initial_signature: String,
) {
    let mut revision = ui.subscribe_revision();
    let mut last_signature = initial_signature;
    let mut latest_signature = last_signature.clone();
    let sample_interval = if backend == UiBackend::Kitty {
        Duration::from_millis(50)
    } else {
        Duration::from_millis(150)
    };
    let mut ticker = tokio::time::interval(sample_interval);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    ticker.tick().await;
    type NotifyFuture =
        Pin<Box<dyn Future<Output = Result<(), rmcp::service::ServiceError>> + Send>>;
    let mut in_flight: Option<NotifyFuture> = None;
    loop {
        if *cancel.borrow() {
            break;
        }
        tokio::select! {
            biased;
            changed = cancel.changed() => {
                if changed.is_err() || *cancel.borrow() {
                    break;
                }
            }
            result = async {
                match in_flight.as_mut() {
                    Some(future) => future.await,
                    None => std::future::pending().await,
                }
            }, if in_flight.is_some() => {
                in_flight = None;
                if result.is_err() {
                    break;
                }
            }
            changed = revision.changed() => {
                if changed.is_err() {
                    break;
                }
                match current_screen_signature(&ui, terminal.as_ref(), backend, true).await {
                    Ok(signature) => latest_signature = signature,
                    Err(ScreenWatchError::Closed) => break,
                    Err(ScreenWatchError::Unavailable) => {}
                }
            }
            _ = ticker.tick() => {
                match current_screen_signature(&ui, terminal.as_ref(), backend, false).await {
                    Ok(signature) => latest_signature = signature,
                    Err(ScreenWatchError::Closed) => break,
                    Err(ScreenWatchError::Unavailable) => {
                        if terminal.as_ref().is_some_and(|terminal| terminal.is_exited()) {
                            break;
                        }
                    }
                }
            }
        }
        if in_flight.is_none() && latest_signature != last_signature {
            last_signature = latest_signature.clone();
            let peer = peer.clone();
            let task_uri = uri.clone();
            in_flight = Some(Box::pin(async move {
                peer.notify_resource_updated(ResourceUpdatedNotificationParam { uri: task_uri })
                    .await
                    .map(|_| ())
            }));
        }
    }
}

impl SubscriptionManager {
    pub fn new() -> Self {
        Self::default()
    }

    pub async fn subscribe(
        &self,
        request: SubscribeRequestParams,
        context: RequestContext<RoleServer>,
        connection_id: &str,
        generation: u64,
        client: SharedNeovimClient,
        kind: ResourceKind,
    ) -> Result<(), McpError> {
        let uri = request.uri;
        {
            let entries = self
                .inner
                .entries
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some(existing) = entries.get(&uri)
                && existing.connection_id == connection_id
                && existing.generation == generation
                && existing.kind == kind
            {
                return Ok(());
            }
        }
        let channel = client.channel_id().ok_or_else(|| {
            McpError::internal_error(
                "connection does not report an RPC channel id".to_string(),
                None,
            )
        })?;
        let setup = call_events_lua(
            &*client,
            json!({
                "op": "subscribe",
                "kind": kind.as_str(),
                "channel": channel
            }),
            None,
        )
        .await?;
        let setup_channel = setup
            .get("channel")
            .and_then(Value::as_u64)
            .unwrap_or(channel);
        let initial_signature = setup
            .get("signature")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let Some(receiver) = client.subscribe_events() else {
            let _ = call_events_lua(
                client.as_ref(),
                json!({
                    "op": "unsubscribe",
                    "kind": kind.as_str(),
                    "channel": channel
                }),
                Some(CLEANUP_TIMEOUT),
            )
            .await;
            return Err(McpError::internal_error(
                "this connection cannot receive target events".to_string(),
                None,
            ));
        };
        let (cancel_tx, cancel_rx) = watch::channel(false);
        let force = Arc::new(Notify::new());
        let peer = context.peer.clone();
        let task_client = client;
        let task_uri = uri.clone();
        let task_force = Arc::clone(&force);
        let handle = tokio::spawn(async move {
            run_subscription_task(
                task_client,
                kind,
                setup_channel,
                task_uri,
                peer,
                receiver,
                cancel_rx,
                task_force,
                initial_signature,
            )
            .await;
        });
        self.inner
            .entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(
                uri,
                SubscriptionRecord {
                    connection_id: connection_id.to_string(),
                    generation,
                    kind,
                    cancel: cancel_tx,
                    force,
                    handle,
                },
            );
        Ok(())
    }

    /// Subscribe to a sandbox screen resource. The watcher compares visible
    /// content signatures so static screens produce no duplicate updates and
    /// at most one update is in flight per subscription.
    pub async fn subscribe_sandbox_screen(
        &self,
        uri: String,
        context: RequestContext<RoleServer>,
        ui: Arc<UiRuntime>,
        terminal: Option<Arc<TerminalHandle>>,
        backend: UiBackend,
    ) -> Result<(), McpError> {
        {
            let entries = self
                .inner
                .entries
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if entries.contains_key(&uri) {
                return Ok(());
            }
        }
        let initial_signature = current_screen_signature(&ui, terminal.as_ref(), backend, false)
            .await
            .map_err(|_| {
                McpError::resource_not_found(
                    "sandbox_screen_unavailable",
                    Some(json!({ "error_type": "source_lost" })),
                )
            })?;
        let (cancel_tx, cancel_rx) = watch::channel(false);
        let peer = context.peer.clone();
        let task_uri = uri.clone();
        let task_ui = ui;
        let task_terminal = terminal;
        let handle = tokio::spawn(async move {
            run_sandbox_screen_task(
                task_ui,
                task_terminal,
                backend,
                task_uri,
                peer,
                cancel_rx,
                initial_signature,
            )
            .await;
        });
        self.inner
            .entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(
                uri.clone(),
                SubscriptionRecord {
                    connection_id: String::new(),
                    generation: 0,
                    kind: ResourceKind::Session,
                    cancel: cancel_tx,
                    force: Arc::new(Notify::new()),
                    handle,
                },
            );
        Ok(())
    }

    pub async fn unsubscribe(
        &self,
        request: UnsubscribeRequestParams,
        connection: Option<(u64, SharedNeovimClient)>,
    ) -> Result<(), McpError> {
        if parse_sandbox_uri(&request.uri).is_ok() {
            let record = self
                .inner
                .entries
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .remove(&request.uri);
            if let Some(record) = record {
                let _ = record.cancel.send(true);
                let mut handle = record.handle;
                if timeout(Duration::from_millis(500), &mut handle)
                    .await
                    .is_err()
                {
                    handle.abort();
                }
            }
            return Ok(());
        }
        let Some((kind, _)) = ResourceKind::parse_uri(&request.uri) else {
            return Ok(());
        };
        let record = self
            .inner
            .entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(&request.uri);
        if let Some(record) = record {
            let _ = record.cancel.send(true);
            let mut handle = record.handle;
            if timeout(Duration::from_millis(500), &mut handle)
                .await
                .is_err()
            {
                handle.abort();
            }
            if let Some((generation, client)) = connection
                && generation == record.generation
                && let Some(channel) = client.channel_id()
            {
                let _ = call_events_lua(
                    client.as_ref(),
                    json!({
                        "op": "unsubscribe",
                        "kind": kind.as_str(),
                        "channel": channel
                    }),
                    Some(CLEANUP_TIMEOUT),
                )
                .await;
            }
        }
        Ok(())
    }

    pub async fn cleanup_connection(
        &self,
        connection_id: &str,
        generation: Option<u64>,
        client: Option<&SharedNeovimClient>,
    ) {
        let _removed = self.take_matching(connection_id, generation);
        if let Some(client) = client
            && let Some(channel) = client.channel_id()
        {
            let _ = call_events_lua(
                client.as_ref(),
                json!({ "op": "cleanup_channel", "channel": channel }),
                Some(CLEANUP_TIMEOUT),
            )
            .await;
        }
    }

    pub fn cancel_connection_sync(&self, connection_id: &str, generation: Option<u64>) {
        let _ = self.take_matching(connection_id, generation);
    }

    fn take_matching(
        &self,
        connection_id: &str,
        generation: Option<u64>,
    ) -> Vec<SubscriptionRecord> {
        let mut entries = self
            .inner
            .entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let keys: Vec<String> = entries
            .iter()
            .filter(|(_, record)| {
                record.connection_id == connection_id
                    && generation.is_none_or(|generation| record.generation == generation)
            })
            .map(|(key, _)| key.clone())
            .collect();
        let mut removed = Vec::new();
        for key in keys {
            if let Some(record) = entries.remove(&key) {
                let _ = record.cancel.send(true);
                record.handle.abort();
                removed.push(record);
            }
        }
        removed
    }

    pub fn notify_kind(&self, connection_id: &str, kind: ResourceKind) {
        let entries = self
            .inner
            .entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        for record in entries.values() {
            if record.connection_id == connection_id && record.kind == kind {
                record.force.notify_one();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sandbox_uri_segments_are_encoded_once_and_extra_paths_rejected() {
        let frame_id = "sess:exp-0001:g1:f2";
        let uri = sandbox_frame_uri("exp-0001", frame_id);
        assert_eq!(
            uri,
            "nvim://sandbox/exp-0001/frames/sess%3Aexp-0001%3Ag1%3Af2"
        );
        let parsed = parse_sandbox_uri(&uri).unwrap();
        assert_eq!(parsed.experiment_id, "exp-0001");
        assert_eq!(
            parsed.kind,
            SandboxResourceKind::Frame(frame_id.to_string())
        );
        let screen = parse_sandbox_uri(&sandbox_screen_uri("exp-0001")).unwrap();
        assert_eq!(screen.kind, SandboxResourceKind::Screen);

        for bad in [
            "nvim://sandbox/exp-0001/screen/extra",
            "nvim://sandbox/exp-0001/frames/sess%3Aexp%253Ag1%253Af2",
            "nvim://sandbox/exp-0001/frames/%2",
            "nvim://sandbox/exp-0001/frames/%ZZ",
            "nvim://sandbox//screen",
            "nvim://sandbox/exp-0001/screen?x=1",
            "nvim://sandbox/exp-0001/screen#frag",
            "nvim://sandbox/exp-0001/frames/a%2Fb",
            "nvim://sandbox/exp-0001/other",
        ] {
            assert!(parse_sandbox_uri(bad).is_err(), "accepted bad URI {bad}");
        }
        assert!(parse_sandbox_uri("nvim-session://abc").is_err());
    }
}
