use std::collections::HashMap;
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
use crate::server::core::SharedNeovimClient;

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
                        if let Some(signature) = event_matches(&event, channel, kind) {
                            if signature != latest {
                                latest = signature;
                                pending = true;
                            }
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
                if let Some(signature) = poll_signature(&client, kind).await {
                    if signature != latest {
                        latest = signature;
                        pending = true;
                    }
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

    pub async fn unsubscribe(
        &self,
        request: UnsubscribeRequestParams,
        connection: Option<(u64, SharedNeovimClient)>,
    ) -> Result<(), McpError> {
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
