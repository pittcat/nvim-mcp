#![allow(rustdoc::invalid_codeblock_attributes)]

use std::collections::{HashMap, VecDeque};
use std::fmt::{self, Display};
use std::marker::PhantomData;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex as StdMutex};

use async_trait::async_trait;
use nvim_rs::{Handler, Neovim, create::tokio as create};
use rmpv::Value;
use serde::de::{self, MapAccess, Visitor};
use serde::{Deserialize, Deserializer};
use tokio::{
    io::AsyncWrite,
    net::TcpStream,
    sync::{Mutex, broadcast},
    time::{Duration, timeout},
};
use tracing::{debug, info, instrument, warn};

use super::{connection::NeovimConnection, error::NeovimError};
use crate::logging::preview_text;

/// Common trait for Neovim client operations
// `async_trait` adds `#[must_use]` to every method; the `Result` return type
// is already `must_use`.
#[allow(clippy::double_must_use)]
#[async_trait]
pub trait NeovimClientTrait: Sync + Send {
    /// Get the target of the Neovim connection
    fn target(&self) -> Option<String>;

    /// Check if the connection is still alive (synchronous check)
    fn is_alive(&self) -> bool;

    /// Disconnect from the current Neovim instance
    async fn disconnect(&self) -> Result<String, NeovimError>;

    /// Get information about all buffers
    async fn get_buffers(&self) -> Result<Vec<BufferInfo>, NeovimError>;

    /// Execute Lua code in Neovim without arguments or timeout
    async fn execute_lua(&self, code: &str) -> Result<Value, NeovimError>;

    /// Execute Lua code in Neovim, passing `args` as RPC arguments (`...` in Lua)
    async fn execute_lua_with_args(
        &self,
        code: &str,
        args: Vec<Value>,
    ) -> Result<Value, NeovimError>;

    /// Execute Lua code in Neovim with arguments, giving up after `timeout`.
    ///
    /// A timeout only means the caller stopped waiting; the Lua code may still
    /// be running in Neovim. The late answer is discarded and never delivered
    /// to a later call. Callers must not retry automatically.
    async fn execute_lua_bounded(
        &self,
        code: &str,
        args: Vec<Value>,
        timeout: Duration,
    ) -> Result<Value, NeovimError>;

    /// Read the editor mode with a short budget through a coalesced fast
    /// request (`nvim_get_mode`). While one probe is pending, later callers
    /// share it instead of issuing additional RPCs.
    async fn get_editor_mode(&self, budget: Duration) -> Result<EditorMode, NeovimError> {
        let _ = budget;
        Err(NeovimError::Api(
            "this client does not support fast editor mode probes".to_string(),
        ))
    }

    /// Wait for a specific notification with timeout
    async fn wait_for_notification(
        &self,
        notification_name: &str,
        timeout_ms: u64,
    ) -> Result<Notification, NeovimError>;

    /// Navigate to a specific position in a document
    async fn navigate(
        &self,
        document: DocumentIdentifier,
        position: Position,
    ) -> Result<NavigateResult, NeovimError>;

    /// Read document content by DocumentIdentifier with optional line range
    async fn read_document(
        &self,
        document: DocumentIdentifier,
        start: i64,
        end: i64,
    ) -> Result<String, NeovimError>;

    /// Navigate after verifying a caller-supplied document expectation in the
    /// same target-side call. Clients that cannot verify it must refuse.
    async fn navigate_checked(
        &self,
        document: DocumentIdentifier,
        position: Position,
        expected: Option<DocumentExpectation>,
    ) -> Result<NavigateResult, NeovimError> {
        if expected.is_some_and(|expected| !expected.is_empty()) {
            return Err(NeovimError::Api(
                "this client cannot verify document expectations".to_string(),
            ));
        }
        self.navigate(document, position).await
    }

    /// Navigate with optional presentation options (mode and centering).
    /// Clients that cannot implement the options fall back to the legacy
    /// navigation contract.
    async fn navigate_with_options(
        &self,
        document: DocumentIdentifier,
        position: Position,
        expected: Option<DocumentExpectation>,
        options: NavigateOptions,
    ) -> Result<NavigateResult, NeovimError> {
        if options.mode.as_deref() == Some("show") || options.center {
            return Err(NeovimError::Api(
                "this client cannot present a location without changing focus".to_string(),
            ));
        }
        self.navigate_checked(document, position, expected).await
    }

    /// Read after verifying a caller-supplied document expectation in the same
    /// target-side call. Clients that cannot verify it must refuse.
    async fn read_document_checked(
        &self,
        document: DocumentIdentifier,
        start: i64,
        end: i64,
        expected: Option<DocumentExpectation>,
    ) -> Result<String, NeovimError> {
        if expected.is_some_and(|expected| !expected.is_empty()) {
            return Err(NeovimError::Api(
                "this client cannot verify document expectations".to_string(),
            ));
        }
        self.read_document(document, start, end).await
    }

    /// Subscribe to target-side event notifications routed separately from
    /// the debug notification tracker. Clients that cannot route events return
    /// `None`.
    fn subscribe_events(&self) -> Option<broadcast::Receiver<NeovimEvent>> {
        None
    }

    /// RPC channel id assigned by the target, if known.
    fn channel_id(&self) -> Option<u64> {
        None
    }
}

/// Notification emitted by a target-side event subscription channel.
#[derive(Debug, Clone)]
pub struct NeovimEvent {
    pub name: String,
    pub args: Vec<Value>,
}

/// Fan-out for target-side event notifications, separate from the debug
/// notification queue so subscriptions never consume debug trace records.
#[derive(Clone)]
pub struct EventTracker {
    sender: broadcast::Sender<NeovimEvent>,
}

impl Default for EventTracker {
    fn default() -> Self {
        let (sender, _) = broadcast::channel(256);
        Self { sender }
    }
}

impl EventTracker {
    pub fn emit(&self, name: String, args: Vec<Value>) {
        let _ = self.sender.send(NeovimEvent { name, args });
    }

    pub fn subscribe(&self) -> broadcast::Receiver<NeovimEvent> {
        self.sender.subscribe()
    }
}

/// Result of the fast `nvim_get_mode` call.
#[derive(
    Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, schemars::JsonSchema, Default,
)]
pub struct EditorMode {
    /// Raw Neovim mode string, preserved verbatim.
    pub mode: String,
    /// Whether the current mode blocks further input until answered.
    pub blocking: bool,
}

/// Notification tracking structure
#[derive(Debug, Clone)]
pub struct Notification {
    pub name: String,
    pub args: Vec<Value>,
    pub timestamp: std::time::SystemTime,
}

/// Separate bounded buffer and broadcast fan-out for `redraw` notifications.
/// Continuous drawing must not depend on (or evict) the generic notification
/// cache used by non-UI RPC consumers.
#[derive(Clone)]
struct RedrawTracker {
    buffer: Arc<Mutex<VecDeque<Notification>>>,
    sender: broadcast::Sender<Notification>,
}

impl Default for RedrawTracker {
    fn default() -> Self {
        let (sender, _) = broadcast::channel(256);
        Self {
            buffer: Arc::new(Mutex::new(VecDeque::new())),
            sender,
        }
    }
}

/// Shared state for notification tracking
#[derive(Clone, Default)]
pub struct NotificationTracker {
    notifications: Arc<Mutex<Vec<Notification>>>,
    notify_wakers: Arc<Mutex<HashMap<String, Vec<tokio::sync::oneshot::Sender<Notification>>>>>,
    redraw: RedrawTracker,
}

/// Configuration for notification cleanup
const MAX_STORED_NOTIFICATIONS: usize = 100;
const NOTIFICATION_EXPIRY_SECONDS: u64 = 30;

impl NotificationTracker {
    /// Clean up expired and excess notifications
    async fn cleanup_notifications(&self) {
        let mut notifications = self.notifications.lock().await;

        // Remove expired notifications
        let now = std::time::SystemTime::now();
        notifications.retain(|n| {
            now.duration_since(n.timestamp)
                .map(|d| d.as_secs() < NOTIFICATION_EXPIRY_SECONDS)
                .unwrap_or(false)
        });

        // If still too many notifications, keep only the most recent ones
        if notifications.len() > MAX_STORED_NOTIFICATIONS {
            let excess = notifications.len() - MAX_STORED_NOTIFICATIONS;
            notifications.drain(0..excess);
        }
    }

    /// Record a notification
    pub async fn record_notification(&self, name: String, args: Vec<Value>) {
        let notification = Notification {
            name: name.clone(),
            args,
            timestamp: std::time::SystemTime::now(),
        };

        // Notify any waiting tasks for this specific notification name first
        let mut wakers = self.notify_wakers.lock().await;
        if let Some(waiters) = wakers.get_mut(&name) {
            while let Some(waker) = waiters.pop() {
                let _ = waker.send(notification.clone());
            }
        }

        // Clean up wakers with no waiters
        wakers.retain(|_, waiters| !waiters.is_empty());
        drop(wakers); // Release lock early

        if name == "redraw" {
            // Route UI redraws away from the generic notification cache. The
            // per-session UI runtime consumes the broadcast channel; the small
            // buffer keeps the legacy `take_redraw_notifications` API working.
            {
                let mut buffer = self.redraw.buffer.lock().await;
                buffer.push_back(notification.clone());
                while buffer.len() > 1_024 {
                    buffer.pop_front();
                }
            }
            let _ = self.redraw.sender.send(notification);
            return;
        }

        // Always store recent notifications for potential future requests
        // but clean up old/excess ones to prevent memory leaks
        {
            let mut notifications = self.notifications.lock().await;
            notifications.push(notification);

            // Trigger cleanup if we're approaching the limit
            if notifications.len() > MAX_STORED_NOTIFICATIONS * 3 / 4 {
                drop(notifications); // Release lock before calling cleanup
                self.cleanup_notifications().await;
            }
        }
    }

    /// Drop buffered generic and redraw notifications and waiting wakers.
    pub async fn clear_buffers(&self) {
        self.notifications.lock().await.clear();
        self.redraw.buffer.lock().await.clear();
        self.notify_wakers.lock().await.clear();
    }

    /// Subscribe to future `redraw` notifications in arrival order.
    pub fn subscribe_redraw(&self) -> broadcast::Receiver<Notification> {
        self.redraw.sender.subscribe()
    }

    /// Take buffered redraw notifications kept for the legacy one-shot API.
    pub async fn take_redraw_notifications(&self) -> Vec<Notification> {
        let mut buffer = self.redraw.buffer.lock().await;
        buffer.drain(..).collect()
    }

    /// Number of buffered generic notifications (test and telemetry helper).
    #[allow(dead_code)]
    pub async fn generic_notification_count(&self) -> usize {
        self.notifications.lock().await.len()
    }

    /// Wait for a specific notification with timeout
    pub async fn wait_for_notification(
        &self,
        notification_name: &str,
        timeout_duration: Duration,
    ) -> Result<Notification, NeovimError> {
        // First check if a recent (non-expired) notification already exists
        if notification_name == "redraw" {
            let buffer = self.redraw.buffer.lock().await;
            let now = std::time::SystemTime::now();
            if let Some(notification) = buffer.iter().rev().find(|n| {
                now.duration_since(n.timestamp)
                    .map(|d| d.as_secs() < NOTIFICATION_EXPIRY_SECONDS)
                    .unwrap_or(false)
            }) {
                return Ok(notification.clone());
            }
        }
        {
            let notifications = self.notifications.lock().await;
            let now = std::time::SystemTime::now();

            if let Some(notification) = notifications
                .iter()
                .rev() // Check most recent first
                .find(|n| {
                    n.name == notification_name
                        && now
                            .duration_since(n.timestamp)
                            .map(|d| d.as_secs() < NOTIFICATION_EXPIRY_SECONDS)
                            .unwrap_or(false)
                })
            {
                return Ok(notification.clone());
            }
        }

        // Create a oneshot channel to wait for the notification
        let (tx, rx) = tokio::sync::oneshot::channel();

        // Register our interest in this notification
        let mut wakers = self.notify_wakers.lock().await;
        wakers
            .entry(notification_name.to_string())
            .or_insert_with(Vec::new)
            .push(tx);

        // Wait for the notification with timeout
        drop(wakers); // Release the lock before awaiting

        match timeout(timeout_duration, rx).await {
            Ok(Ok(notification)) => Ok(notification),
            Ok(Err(_)) => Err(NeovimError::Api(
                "Notification channel closed unexpectedly".to_string(),
            )),
            Err(_) => Err(NeovimError::Api(format!(
                "Timeout waiting for notification: {}",
                notification_name
            ))),
        }
    }

    /// Clear all recorded notifications
    /// Remove and return recorded notifications with this name.
    #[allow(dead_code)]
    pub async fn take_notifications_named(&self, name: &str) -> Vec<Notification> {
        let mut notifications = self.notifications.lock().await;
        let all = std::mem::take(&mut *notifications);
        let (matching, rest): (Vec<_>, Vec<_>) = all
            .into_iter()
            .partition(|notification| notification.name == name);
        *notifications = rest;
        matching
    }

    /// Manually trigger cleanup of expired notifications
    #[allow(dead_code)]
    pub(crate) async fn cleanup_expired_notifications(&self) {
        self.cleanup_notifications().await;
    }

    /// Get current notification statistics (for debugging/monitoring)
    #[allow(dead_code)]
    pub(crate) async fn get_stats(&self) -> (usize, usize) {
        let notifications = self.notifications.lock().await;
        let wakers = self.notify_wakers.lock().await;
        (notifications.len(), wakers.len())
    }
}

pub struct NeovimHandler<T> {
    _marker: std::marker::PhantomData<T>,
    notification_tracker: NotificationTracker,
    event_tracker: EventTracker,
}

impl<T> NeovimHandler<T> {
    pub fn new() -> Self {
        NeovimHandler {
            _marker: std::marker::PhantomData,
            notification_tracker: NotificationTracker::default(),
            event_tracker: EventTracker::default(),
        }
    }

    pub fn notification_tracker(&self) -> NotificationTracker {
        self.notification_tracker.clone()
    }

    pub fn event_tracker(&self) -> EventTracker {
        self.event_tracker.clone()
    }
}

impl<T> Clone for NeovimHandler<T> {
    fn clone(&self) -> Self {
        NeovimHandler {
            _marker: std::marker::PhantomData,
            notification_tracker: self.notification_tracker.clone(),
            event_tracker: self.event_tracker.clone(),
        }
    }
}

impl<T> Handler for NeovimHandler<T>
where
    T: futures::AsyncWrite + Send + Sync + Unpin + 'static,
{
    type Writer = T;

    async fn handle_notify(&self, name: String, args: Vec<Value>, _neovim: Neovim<T>) {
        info!("handling notification: {name:?}");
        if name == "nvim_mcp_event" || name.starts_with("nvim_mcp_event:") {
            self.event_tracker.emit(name, args);
            return;
        }
        self.notification_tracker
            .record_notification(name, args)
            .await;
    }

    async fn handle_request(
        &self,
        name: String,
        _args: Vec<Value>,
        _neovim: Neovim<T>,
    ) -> Result<Value, Value> {
        info!("handling request: {name:?}");
        match name.as_ref() {
            "ping" => Ok(Value::from("pong")),
            _ => Ok(Value::Nil),
        }
    }
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct BufferInfo {
    pub id: u64,
    pub name: String,
    pub line_count: u64,
}

/// Text documents are identified using a URI.
/// On the protocol level, URIs are passed as strings.
#[derive(Debug, serde::Deserialize, serde::Serialize, schemars::JsonSchema)]
pub struct TextDocumentIdentifier {
    /// The text document's URI.
    uri: String,
    /// The version number of this document. If an optional versioned text document
    /// identifier is sent from the server to the client and the file is not
    /// open in the editor (the server has not received an open notification
    /// before) the server can send `null` to indicate that the version is
    /// known and the content on disk is the master (as specified with document
    /// content ownership).
    ///
    /// The version number of a document will increase after each change,
    /// including undo/redo. The number doesn't need to be consecutive.
    version: Option<i32>,
}

/// This is a Visitor that forwards string types to T's `FromStr` impl and
/// forwards map types to T's `Deserialize` impl. The `PhantomData` is to
/// keep the compiler from complaining about T being an unused generic type
/// parameter. We need T in order to know the Value type for the Visitor
/// impl.
struct StringOrStruct<T>(PhantomData<fn() -> T>);

impl<'de, T> Visitor<'de> for StringOrStruct<T>
where
    T: Deserialize<'de> + FromStr,
    <T as FromStr>::Err: Display,
{
    type Value = T;

    fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
        formatter.write_str("string or map")
    }

    fn visit_str<E>(self, value: &str) -> Result<T, E>
    where
        E: de::Error,
    {
        FromStr::from_str(value).map_err(de::Error::custom)
    }

    fn visit_map<M>(self, map: M) -> Result<T, M::Error>
    where
        M: MapAccess<'de>,
    {
        // `MapAccessDeserializer` is a wrapper that turns a `MapAccess`
        // into a `Deserializer`, allowing it to be used as the input to T's
        // `Deserialize` implementation. T then deserializes itself using
        // the entries from the map visitor.
        Deserialize::deserialize(de::value::MapAccessDeserializer::new(map))
    }
}

/// Custom deserializer function that handles both formats
pub fn string_or_struct<'de, T, D>(deserializer: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de> + FromStr,
    <T as FromStr>::Err: Display,
{
    deserializer.deserialize_any(StringOrStruct(PhantomData))
}

/// Universal identifier for text documents supporting multiple reference types
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DocumentIdentifier {
    /// Reference by Neovim buffer ID (for currently open files)
    BufferId(u64),
    /// Reference by project-relative path
    ProjectRelativePath(PathBuf),
    /// Reference by absolute file path
    AbsolutePath(PathBuf),
}

macro_rules! impl_fromstr_serde_json {
    ($type:ty) => {
        impl FromStr for $type {
            type Err = serde_json::Error;

            fn from_str(s: &str) -> Result<Self, Self::Err> {
                serde_json::from_str(s)
            }
        }
    };
}

impl_fromstr_serde_json!(DocumentIdentifier);

impl DocumentIdentifier {
    /// Create from buffer ID
    pub fn from_buffer_id(buffer_id: u64) -> Self {
        Self::BufferId(buffer_id)
    }

    /// Create from project-relative path
    pub fn from_project_path<P: Into<PathBuf>>(path: P) -> Self {
        Self::ProjectRelativePath(path.into())
    }

    /// Create from absolute path
    pub fn from_absolute_path<P: Into<PathBuf>>(path: P) -> Self {
        Self::AbsolutePath(path.into())
    }
}

/// Position in a text document expressed as zero-based line and zero-based character offset.
/// A position is between two characters like an 'insert' cursor in an editor.
#[derive(Debug, Clone, Default, serde::Deserialize, serde::Serialize, schemars::JsonSchema)]
pub struct Position {
    /// Line position in a document (zero-based).
    pub line: u64,
    /// Character offset on a line in a document (zero-based).
    pub character: u64,
}

/// Presentation options for navigation.
#[derive(Debug, Clone, Default, serde::Deserialize, serde::Serialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub struct NavigateOptions {
    /// `"switch"` (default, legacy behavior) changes the current window;
    /// `"show"` presents the location by reusing a window or opening a split
    /// while preserving input focus.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    /// Force a new split instead of reusing an eligible window in `show` mode
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub force_split: bool,
    /// Center the target line in the window
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub center: bool,
}

/// Result of a navigate operation
#[derive(Debug, Clone, serde::Deserialize, serde::Serialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub struct NavigateResult {
    /// The path of the file to open
    pub path: String,
    /// The line number (0-based)
    pub line: u64,
    /// The column number (0-based)
    pub column: u64,
    /// The buffer that was displayed
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub buffer_id: Option<u64>,
    /// The window that shows the target
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_id: Option<u64>,
    /// Whether the input focus window was preserved
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub focus_preserved: Option<bool>,
    /// Whether an existing window was reused
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reused_window: Option<bool>,
    /// Whether a new window was created
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_window: Option<bool>,
    /// Whether the target line was centered
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub centered: Option<bool>,
}

/// Context a caller expects to still hold before a document operation runs.
///
/// The check happens target-side in the same RPC call, so the client can never
/// move to a different buffer between verification and execution.
#[derive(Debug, Clone, Default, serde::Deserialize, serde::Serialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub struct DocumentExpectation {
    /// The document must be this buffer
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub buffer_id: Option<u64>,
    /// The resolved document path must equal this path
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// The buffer must still have this `changedtick`
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub changedtick: Option<i64>,
}

impl DocumentExpectation {
    pub fn is_empty(&self) -> bool {
        self.buffer_id.is_none() && self.path.is_none() && self.changedtick.is_none()
    }
}

/// Parameters for text document position requests
#[derive(Debug, serde::Deserialize, serde::Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct TextDocumentPositionParams {
    /// The text document identifier
    pub text_document: TextDocumentIdentifier,
    /// The position in the text document
    pub position: Position,
}

/// Read document parameters
#[derive(Debug, serde::Deserialize, serde::Serialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub struct ReadDocumentParams {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub buffer_id: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file_path: Option<String>,
    pub start_line: i64,
    pub end_line: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expected: Option<DocumentExpectation>,
}

impl ReadDocumentParams {
    fn buffer_id(id: u64, start: i64, end: i64) -> Self {
        Self {
            buffer_id: Some(id),
            file_path: None,
            start_line: start,
            end_line: end,
            expected: None,
        }
    }

    fn path<P: AsRef<Path>>(path: P, start: i64, end: i64) -> Self {
        Self {
            buffer_id: None,
            file_path: Some(path.as_ref().to_string_lossy().to_string()),
            start_line: start,
            end_line: end,
            expected: None,
        }
    }
}

/// Configuration for Neovim client operations
#[derive(Debug, Clone, Default)]
pub struct NeovimClientConfig {}

/// Shared state of a Neovim client. Clones of a client share this state, so a
/// disconnect through any handle is visible to all of them.
struct ClientInner<T>
where
    T: AsyncWrite + Send + 'static,
{
    connection: StdMutex<Option<NeovimConnection<T>>>,
    notification_tracker: StdMutex<Option<NotificationTracker>>,
    event_tracker: StdMutex<Option<EventTracker>>,
    channel_id: StdMutex<Option<u64>>,
    disconnected: AtomicBool,
    mode_probe: StdMutex<Option<Arc<ModeProbe>>>,
}

#[derive(Clone)]
enum ModeProbeOutcome {
    Ok(EditorMode),
    Connection(String),
    Api(String),
}

impl ModeProbeOutcome {
    fn into_result(self) -> Result<EditorMode, NeovimError> {
        match self {
            ModeProbeOutcome::Ok(mode) => Ok(mode),
            ModeProbeOutcome::Connection(message) => Err(NeovimError::Connection(message)),
            ModeProbeOutcome::Api(message) => Err(NeovimError::Api(message)),
        }
    }
}

struct ModeProbe {
    outcome: StdMutex<Option<ModeProbeOutcome>>,
    notify: tokio::sync::Notify,
}

impl<T> Drop for ClientInner<T>
where
    T: AsyncWrite + Send + 'static,
{
    fn drop(&mut self) {
        // Closing the last client handle must stop the msgpack-rpc task; a
        // dropped JoinHandle would otherwise leave it running forever.
        if let Some(connection) = self
            .connection
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take()
        {
            connection.io_handler.abort();
        }
    }
}

pub struct NeovimClient<T>
where
    T: AsyncWrite + Send + 'static,
{
    inner: Arc<ClientInner<T>>,
    config: NeovimClientConfig,
}

impl<T> Default for NeovimClient<T>
where
    T: AsyncWrite + Send + 'static,
{
    fn default() -> Self {
        Self {
            inner: Arc::new(ClientInner {
                connection: StdMutex::new(None),
                notification_tracker: StdMutex::new(None),
                event_tracker: StdMutex::new(None),
                channel_id: StdMutex::new(None),
                disconnected: AtomicBool::new(false),
                mode_probe: StdMutex::new(None),
            }),
            config: NeovimClientConfig::default(),
        }
    }
}

impl<T> Clone for NeovimClient<T>
where
    T: AsyncWrite + Send + 'static,
{
    fn clone(&self) -> Self {
        Self {
            inner: Arc::clone(&self.inner),
            config: self.config.clone(),
        }
    }
}

impl<T> ClientInner<T>
where
    T: AsyncWrite + Send + 'static,
{
    fn connection(&self) -> Result<NeovimConnection<T>, NeovimError> {
        let guard = self
            .connection
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.clone().ok_or_else(|| {
            NeovimError::Connection("Not connected to any Neovim instance".to_string())
        })
    }

    fn install(
        &self,
        connection: NeovimConnection<T>,
        tracker: NotificationTracker,
        event_tracker: EventTracker,
        channel_id: Option<u64>,
    ) {
        *self
            .connection
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(connection);
        *self
            .notification_tracker
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(tracker);
        *self
            .event_tracker
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(event_tracker);
        *self
            .channel_id
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = channel_id;
        self.disconnected.store(false, Ordering::SeqCst);
    }

    /// Complete a pending mode probe exactly once and release the slot.
    fn finish_mode_probe(&self, probe: &Arc<ModeProbe>, outcome: ModeProbeOutcome) {
        let mut guard = probe
            .outcome
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if guard.is_none() {
            *guard = Some(outcome);
        }
        drop(guard);
        probe.notify.notify_waiters();
        let mut slot = self
            .mode_probe
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if slot
            .as_ref()
            .is_some_and(|current| Arc::ptr_eq(current, probe))
        {
            *slot = None;
        }
    }
}

fn parse_mode_value(value: &Value) -> Result<EditorMode, String> {
    let entries = value
        .as_map()
        .ok_or_else(|| "nvim_get_mode did not return a map".to_string())?;
    let mut mode = None;
    let mut blocking = None;
    for (key, value) in entries {
        match key.as_str() {
            Some("mode") => {
                mode = value.as_str().map(str::to_string);
            }
            Some("blocking") => {
                blocking = value.as_bool();
            }
            _ => {}
        }
    }
    let mode = mode.ok_or_else(|| "nvim_get_mode response has no mode".to_string())?;
    let blocking = blocking.ok_or_else(|| "nvim_get_mode response has no blocking".to_string())?;
    Ok(EditorMode { mode, blocking })
}

async fn run_mode_probe<T>(connection: NeovimConnection<T>) -> ModeProbeOutcome
where
    T: AsyncWrite + Send + 'static,
{
    match connection.nvim.call("nvim_get_mode", Vec::new()).await {
        Ok(Ok(value)) => match parse_mode_value(&value) {
            Ok(mode) => ModeProbeOutcome::Ok(mode),
            Err(message) => ModeProbeOutcome::Api(message),
        },
        Ok(Err(value)) => ModeProbeOutcome::Api(format!("nvim_get_mode failed: {value:?}")),
        Err(error) if error.is_channel_closed() => {
            ModeProbeOutcome::Connection(format!("Neovim connection lost: {error}"))
        }
        Err(error) => ModeProbeOutcome::Api(format!("nvim_get_mode failed: {error}")),
    }
}

#[cfg(unix)]
pub type Connection = tokio::net::UnixStream;
#[cfg(windows)]
pub type Connection = tokio::net::windows::named_pipe::NamedPipeClient;

/// Creates a TextDocumentIdentifier from a file path
/// This utility function works independently of Neovim buffers
#[allow(dead_code)]
pub fn make_text_document_identifier_from_path<P: AsRef<Path>>(
    file_path: P,
) -> Result<TextDocumentIdentifier, NeovimError> {
    let path = file_path.as_ref();

    // Convert to absolute path and canonicalize
    let absolute_path = path.canonicalize().map_err(|e| {
        NeovimError::Api(format!("Failed to resolve path {}: {}", path.display(), e))
    })?;

    // Convert to file:// URI
    let uri = format!("file://{}", absolute_path.display());

    Ok(TextDocumentIdentifier {
        uri,
        version: None, // No version for path-based identifiers
    })
}

/// Nvim execute_lua custom result type
#[derive(Debug, serde::Deserialize)]
pub enum NvimExecuteLuaResult<T> {
    #[serde(rename = "err_msg")]
    Error(String),
    #[serde(rename = "result")]
    Ok(T),
}

impl<T> From<NvimExecuteLuaResult<T>> for Result<T, NeovimError> {
    fn from(val: NvimExecuteLuaResult<T>) -> Self {
        use NvimExecuteLuaResult::*;
        match val {
            Ok(result) => Result::Ok(result),
            Error(msg) => Err(NeovimError::Api(msg)),
        }
    }
}

impl NeovimClient<Connection> {
    #[instrument(skip_all)]
    pub async fn connect_path(&mut self, path: &str) -> Result<(), NeovimError> {
        if let Some(target) = self.target() {
            return Err(NeovimError::Connection(format!(
                "Already connected to {target}. Disconnect first."
            )));
        }

        debug!("Attempting to connect to Neovim at {}", path);
        info!(
            context_id = format!("sock:{}", preview_text(path, 48)),
            "Connecting via socket to Neovim"
        );
        let handler = NeovimHandler::new();
        let notification_tracker = handler.notification_tracker();
        let event_tracker = handler.event_tracker();
        match create::new_path(path, handler).await {
            Ok((nvim, io_handler)) => {
                let channel_id = match nvim.get_api_info().await {
                    Ok(values) => values.first().and_then(|value| match value {
                        Value::Integer(integer) => integer.as_u64(),
                        _ => None,
                    }),
                    Err(_) => None,
                };
                let connection =
                    NeovimConnection::new(nvim, Arc::new(io_handler), path.to_string());
                self.inner
                    .install(connection, notification_tracker, event_tracker, channel_id);
                debug!("Successfully connected to Neovim at {}", path);
                info!(
                    context_id = format!("sock:{}", preview_text(path, 48)),
                    "Socket connection established"
                );
                Ok(())
            }
            Err(e) => {
                debug!("Failed to connect to Neovim at {}: {}", path, e);
                warn!(
                    context_id = format!("sock:{}", preview_text(path, 48)),
                    "Socket connection failed: {}", e
                );
                Err(NeovimError::Connection(format!("Connection failed: {e}")))
            }
        }
    }
}

impl NeovimClient<TcpStream> {
    #[instrument(skip_all)]
    pub async fn connect_tcp(&mut self, address: &str) -> Result<(), NeovimError> {
        if let Some(target) = self.target() {
            return Err(NeovimError::Connection(format!(
                "Already connected to {target}. Disconnect first."
            )));
        }

        debug!("Attempting to connect to Neovim at {}", address);
        info!(
            context_id = format!("tcp:{}", preview_text(address, 48)),
            "Connecting via TCP to Neovim"
        );
        let handler = NeovimHandler::new();
        let notification_tracker = handler.notification_tracker();
        let event_tracker = handler.event_tracker();
        match create::new_tcp(address, handler).await {
            Ok((nvim, io_handler)) => {
                let channel_id = match nvim.get_api_info().await {
                    Ok(values) => values.first().and_then(|value| match value {
                        Value::Integer(integer) => integer.as_u64(),
                        _ => None,
                    }),
                    Err(_) => None,
                };
                let connection =
                    NeovimConnection::new(nvim, Arc::new(io_handler), address.to_string());
                self.inner
                    .install(connection, notification_tracker, event_tracker, channel_id);
                debug!("Successfully connected to Neovim at {}", address);
                info!(
                    context_id = format!("tcp:{}", preview_text(address, 48)),
                    "TCP connection established"
                );
                Ok(())
            }
            Err(e) => {
                debug!("Failed to connect to Neovim at {}: {}", address, e);
                warn!(
                    context_id = format!("tcp:{}", preview_text(address, 48)),
                    "TCP connection failed: {}", e
                );
                Err(NeovimError::Connection(format!("Connection failed: {e}")))
            }
        }
    }
}

impl<T> NeovimClient<T>
where
    T: AsyncWrite + Send + 'static,
{
    /// Configure the Neovim client with custom settings
    #[allow(dead_code)]
    pub fn with_config(mut self, config: NeovimClientConfig) -> Self {
        self.config = config;
        self
    }

    fn connection(&self) -> Result<NeovimConnection<T>, NeovimError> {
        self.inner.connection()
    }

    /// Attach this client as a remote UI with an ext_linegrid grid.
    pub async fn ui_attach(&self, width: i64, height: i64) -> Result<(), NeovimError> {
        let conn = self.connection()?;
        let mut options = nvim_rs::UiAttachOptions::new();
        options.set_linegrid_external(true);
        conn.nvim
            .ui_attach(width, height, &options)
            .await
            .map_err(|e| NeovimError::Api(format!("nvim_ui_attach failed: {e}")))
    }

    /// Detach the remote UI previously attached by [`Self::ui_attach`].
    pub async fn ui_detach(&self) -> Result<(), NeovimError> {
        let conn = self.connection()?;
        conn.nvim
            .call("nvim_ui_detach", Vec::new())
            .await
            .map_err(|e| NeovimError::Api(format!("nvim_ui_detach failed: {e}")))?
            .map(|_| ())
            .map_err(|e| NeovimError::Api(format!("nvim_ui_detach failed: {e:?}")))
    }

    /// Take and return all buffered `redraw` notifications.
    pub async fn take_redraw_notifications(&self) -> Vec<Notification> {
        let tracker = self
            .inner
            .notification_tracker
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        match tracker {
            Some(tracker) => tracker.take_redraw_notifications().await,
            None => Vec::new(),
        }
    }

    /// Subscribe to ordered `redraw` notifications before attaching a UI.
    pub fn subscribe_redraw(&self) -> Option<broadcast::Receiver<Notification>> {
        let tracker = self
            .inner
            .notification_tracker
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()?;
        Some(tracker.subscribe_redraw())
    }

    /// Request a size change for the currently attached external UI.
    pub async fn ui_try_resize(&self, width: i64, height: i64) -> Result<(), NeovimError> {
        let conn = self.connection()?;
        conn.nvim
            .ui_try_resize(width, height)
            .await
            .map_err(|e| NeovimError::Api(format!("nvim_ui_try_resize failed: {e}")))
    }

    /// Run Lua through `nvim_exec_lua`, optionally giving up after `bound`.
    async fn exec_lua_inner(
        &self,
        code: &str,
        args: Vec<Value>,
        bound: Option<Duration>,
    ) -> Result<Value, NeovimError> {
        if code.trim().is_empty() {
            return Err(NeovimError::Api("Lua code cannot be empty".to_string()));
        }

        let conn = self.connection()?;
        if conn.io_handler.is_finished() {
            return Err(NeovimError::Connection(
                "Neovim connection lost before the call was sent".to_string(),
            ));
        }

        let call = conn.nvim.exec_lua(code, args);
        let result = match bound {
            Some(limit) => match timeout(limit, call).await {
                Ok(result) => result,
                Err(_) => {
                    // Dropping `call` discards its pending answer; the Lua code
                    // itself may still be running inside Neovim.
                    return Err(NeovimError::Timeout(format!(
                        "no answer within {} ms; the Lua code may still be running in Neovim and was not retried",
                        limit.as_millis()
                    )));
                }
            },
            None => call.await,
        };

        match result {
            Ok(value) => Ok(value),
            Err(e) if e.is_channel_closed() => Err(NeovimError::Connection(format!(
                "Neovim connection lost: {e}"
            ))),
            Err(e) => Err(NeovimError::Api(format!("Lua execution failed: {e}"))),
        }
    }

    /// Get project root directory from Neovim (working directory)
    #[instrument(skip_all)]
    async fn get_project_root(&self) -> Result<PathBuf, NeovimError> {
        let value = self
            .exec_lua_inner("return vim.fn.getcwd()", Vec::new(), None)
            .await?;
        let cwd = value
            .as_str()
            .ok_or_else(|| NeovimError::Api("Invalid working directory format".to_string()))?;
        Ok(PathBuf::from(cwd))
    }

    /// Resolve DocumentIdentifier to TextDocumentIdentifier for buffer-based operations
    #[instrument(skip_all)]
    async fn resolve_text_document_identifier(
        &self,
        identifier: &DocumentIdentifier,
    ) -> Result<TextDocumentIdentifier, NeovimError> {
        match identifier {
            DocumentIdentifier::BufferId(buffer_id) => {
                let uri = self
                    .exec_lua_inner(
                        "return vim.uri_from_bufnr(...)",
                        vec![Value::from(*buffer_id)],
                        None,
                    )
                    .await?;
                let uri_str = uri
                    .as_str()
                    .ok_or_else(|| NeovimError::Api("Invalid buffer URI format".to_string()))?;
                Ok(TextDocumentIdentifier {
                    uri: uri_str.to_string(),
                    version: None,
                })
            }
            DocumentIdentifier::ProjectRelativePath(rel_path) => {
                // Get project root from Neovim
                let project_root = self.get_project_root().await?;
                let absolute_path = project_root.join(rel_path);
                make_text_document_identifier_from_path(absolute_path)
            }
            DocumentIdentifier::AbsolutePath(abs_path) => {
                // Use the existing path-based helper function
                make_text_document_identifier_from_path(abs_path)
            }
        }
    }

    #[instrument(skip_all)]
    pub(crate) async fn clear_caches(&self) {
        let tracker = self
            .inner
            .notification_tracker
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
        if let Some(tracker) = tracker {
            tracker.clear_buffers().await;
        }
        let _ = self
            .inner
            .event_tracker
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
    }
}

#[async_trait]
impl<T> NeovimClientTrait for NeovimClient<T>
where
    T: AsyncWrite + Send + 'static,
{
    fn subscribe_events(&self) -> Option<broadcast::Receiver<NeovimEvent>> {
        self.inner
            .event_tracker
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .as_ref()
            .map(EventTracker::subscribe)
    }

    fn channel_id(&self) -> Option<u64> {
        *self
            .inner
            .channel_id
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn target(&self) -> Option<String> {
        self.inner
            .connection
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .as_ref()
            .map(|c| c.target().to_string())
    }

    #[instrument(skip_all)]
    fn is_alive(&self) -> bool {
        // Check that a connection exists and its io_handler is still running
        !self.inner.disconnected.load(Ordering::SeqCst)
            && self
                .inner
                .connection
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .as_ref()
                .is_some_and(|conn| !conn.io_handler.is_finished())
    }

    async fn disconnect(&self) -> Result<String, NeovimError> {
        debug!("Attempting to disconnect from Neovim");
        let context_id = self
            .target()
            .map(|target| preview_text(&target, 48))
            .unwrap_or_else(|| "nvim-client".to_string());

        let connection = self
            .inner
            .connection
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
        self.inner.disconnected.store(true, Ordering::SeqCst);
        if let Some(probe) = self
            .inner
            .mode_probe
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take()
        {
            self.inner.finish_mode_probe(
                &probe,
                ModeProbeOutcome::Connection(
                    "Neovim connection was disconnected while the mode probe was pending"
                        .to_string(),
                ),
            );
        }

        if let Some(connection) = connection {
            let target = connection.target().to_string();
            let io_handler = Arc::clone(&connection.io_handler);
            connection.io_handler.abort();

            // Clear notification tracker to free memory
            let tracker = self
                .inner
                .notification_tracker
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .take();
            let _event_tracker = self
                .inner
                .event_tracker
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .take();
            let _channel_id = self
                .inner
                .channel_id
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .take();
            if let Some(tracker) = tracker {
                tracker.clear_buffers().await;
            }
            drop(connection);
            for _ in 0..64 {
                if io_handler.is_finished() {
                    break;
                }
                tokio::task::yield_now().await;
            }

            debug!("Successfully disconnected from Neovim at {}", target);
            info!(context_id = context_id, "Disconnected from Neovim");
            Ok(target)
        } else {
            Err(NeovimError::Connection(
                "Not connected to any Neovim instance".to_string(),
            ))
        }
    }

    #[instrument(skip_all)]
    async fn get_buffers(&self) -> Result<Vec<BufferInfo>, NeovimError> {
        debug!("Getting buffer information");
        let context_id = self
            .target()
            .map(|target| preview_text(&target, 48))
            .unwrap_or_else(|| "nvim-client".to_string());

        // Use inline Lua to get buffer information
        let lua_code = r#"
            local buffers = {}
            for _, buf in ipairs(vim.api.nvim_list_bufs()) do
                if vim.api.nvim_buf_is_valid(buf) then
                    local name = vim.api.nvim_buf_get_name(buf)
                    local lines = vim.api.nvim_buf_line_count(buf)
                    table.insert(buffers, {
                        id = buf,
                        name = name,
                        line_count = lines
                    })
                end
            end
            return vim.json.encode(buffers)
        "#;

        let buffers = self.execute_lua(lua_code).await?;
        let buffers = buffers
            .as_str()
            .ok_or_else(|| NeovimError::Api("Invalid buffer list format".to_string()))?;
        let buffers: Vec<BufferInfo> = serde_json::from_str(buffers)
            .map_err(|e| NeovimError::Api(format!("Failed to parse buffers: {e}")))?;
        debug!(context_id = context_id, "Found {} buffers", buffers.len());
        Ok(buffers)
    }

    #[instrument(skip_all)]
    async fn execute_lua(&self, code: &str) -> Result<Value, NeovimError> {
        self.exec_lua_inner(code, Vec::new(), None).await
    }

    #[instrument(skip_all)]
    async fn execute_lua_with_args(
        &self,
        code: &str,
        args: Vec<Value>,
    ) -> Result<Value, NeovimError> {
        self.exec_lua_inner(code, args, None).await
    }

    #[instrument(skip_all)]
    async fn execute_lua_bounded(
        &self,
        code: &str,
        args: Vec<Value>,
        timeout: Duration,
    ) -> Result<Value, NeovimError> {
        self.exec_lua_inner(code, args, Some(timeout)).await
    }

    #[instrument(skip_all)]
    async fn get_editor_mode(&self, budget: Duration) -> Result<EditorMode, NeovimError> {
        let connection = self.connection()?;
        if connection.io_handler.is_finished() {
            return Err(NeovimError::Connection(
                "Neovim connection lost before the mode probe was sent".to_string(),
            ));
        }
        let probe = {
            let mut slot = self
                .inner
                .mode_probe
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some(existing) = slot.as_ref() {
                Arc::clone(existing)
            } else {
                let probe = Arc::new(ModeProbe {
                    outcome: StdMutex::new(None),
                    notify: tokio::sync::Notify::new(),
                });
                *slot = Some(Arc::clone(&probe));
                let inner = Arc::clone(&self.inner);
                let task_probe = Arc::clone(&probe);
                tokio::spawn(async move {
                    let outcome = run_mode_probe(connection).await;
                    inner.finish_mode_probe(&task_probe, outcome);
                });
                probe
            }
        };
        let wait = async {
            loop {
                let notified = probe.notify.notified();
                if let Some(outcome) = probe
                    .outcome
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .clone()
                {
                    return outcome.into_result();
                }
                notified.await;
            }
        };
        match timeout(budget, wait).await {
            Ok(result) => result,
            Err(_) => Err(NeovimError::Timeout(format!(
                "mode probe did not answer within {} ms; the pending probe is shared until its reply arrives",
                budget.as_millis()
            ))),
        }
    }

    #[instrument(skip_all)]
    async fn wait_for_notification(
        &self,
        notification_name: &str,
        timeout_ms: u64,
    ) -> Result<Notification, NeovimError> {
        debug!(
            "Waiting for notification: {} with timeout: {}ms",
            notification_name, timeout_ms
        );

        let tracker = self
            .inner
            .notification_tracker
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
            .ok_or_else(|| {
                NeovimError::Connection("Not connected to any Neovim instance".to_string())
            })?;

        tracker
            .wait_for_notification(notification_name, Duration::from_millis(timeout_ms))
            .await
    }

    #[instrument(skip_all)]
    async fn navigate(
        &self,
        document: DocumentIdentifier,
        position: Position,
    ) -> Result<NavigateResult, NeovimError> {
        self.navigate_checked(document, position, None).await
    }

    #[instrument(skip_all)]
    async fn navigate_checked(
        &self,
        document: DocumentIdentifier,
        position: Position,
        expected: Option<DocumentExpectation>,
    ) -> Result<NavigateResult, NeovimError> {
        self.navigate_with_options(document, position, expected, NavigateOptions::default())
            .await
    }

    async fn navigate_with_options(
        &self,
        document: DocumentIdentifier,
        position: Position,
        expected: Option<DocumentExpectation>,
        options: NavigateOptions,
    ) -> Result<NavigateResult, NeovimError> {
        let context_id = self
            .target()
            .map(|target| preview_text(&target, 48))
            .unwrap_or_else(|| "nvim-client".to_string());
        // Navigation must let the target validate missing or unreadable paths
        // without changing anything visibly, so do not fail path resolution
        // merely because the file does not exist on disk yet.
        let text_document = match &document {
            DocumentIdentifier::BufferId(_) => {
                self.resolve_text_document_identifier(&document).await?
            }
            DocumentIdentifier::AbsolutePath(path) => {
                match make_text_document_identifier_from_path(path) {
                    Ok(identifier) => identifier,
                    Err(_) => TextDocumentIdentifier {
                        uri: format!("file://{}", path.display()),
                        version: None,
                    },
                }
            }
            DocumentIdentifier::ProjectRelativePath(relative) => {
                let absolute = self.get_project_root().await?.join(relative);
                match make_text_document_identifier_from_path(&absolute) {
                    Ok(identifier) => identifier,
                    Err(_) => TextDocumentIdentifier {
                        uri: format!("file://{}", absolute.display()),
                        version: None,
                    },
                }
            }
        };

        let mut params = serde_json::to_value(TextDocumentPositionParams {
            text_document,
            position,
        })
        .unwrap_or_default();
        if let Some(expected) = expected
            && !expected.is_empty()
        {
            params["expected"] = serde_json::to_value(expected).unwrap_or_default();
        }
        if let Some(mode) = options.mode.as_deref() {
            params["mode"] = serde_json::Value::String(mode.to_string());
        }
        if options.force_split {
            params["force_split"] = serde_json::Value::Bool(true);
        }
        if options.center {
            params["center"] = serde_json::Value::Bool(true);
        }

        let result = self
            .exec_lua_inner(
                include_str!("lua/navigate.lua"),
                vec![Value::from(params.to_string())],
                None,
            )
            .await?;

        let raw = result
            .as_str()
            .ok_or_else(|| NeovimError::Api("Invalid navigate result format".to_string()))?;
        let output: Result<NavigateResult, NeovimError> =
            serde_json::from_str::<NvimExecuteLuaResult<NavigateResult>>(raw)
                .map_err(|e| NeovimError::Api(format!("Failed to parse navigate result: {e}")))?
                .into();
        if let Ok(ref navigate_result) = output {
            debug!(
                context_id = context_id,
                "Navigation complete: {}",
                preview_text(&navigate_result.path, 120)
            );
        }
        output
    }

    #[instrument(skip_all)]
    async fn read_document(
        &self,
        document: DocumentIdentifier,
        start: i64,
        end: i64,
    ) -> Result<String, NeovimError> {
        self.read_document_checked(document, start, end, None).await
    }

    #[instrument(skip_all)]
    async fn read_document_checked(
        &self,
        document: DocumentIdentifier,
        start: i64,
        end: i64,
        expected: Option<DocumentExpectation>,
    ) -> Result<String, NeovimError> {
        let context_id = self
            .target()
            .map(|target| preview_text(&target, 48))
            .unwrap_or_else(|| "nvim-client".to_string());
        let mut params = match &document {
            DocumentIdentifier::BufferId(buffer_id) => {
                ReadDocumentParams::buffer_id(*buffer_id, start, end)
            }
            DocumentIdentifier::ProjectRelativePath(rel_path) => {
                // Get project root and construct absolute path
                let project_root = self.get_project_root().await?;
                let absolute_path = project_root.join(rel_path);
                ReadDocumentParams::path(absolute_path, start, end)
            }
            DocumentIdentifier::AbsolutePath(abs_path) => {
                ReadDocumentParams::path(abs_path, start, end)
            }
        };
        params.expected = expected.filter(|expected| !expected.is_empty());
        let result = self
            .exec_lua_inner(
                include_str!("lua/read_document.lua"),
                vec![Value::from(serde_json::to_string(&params).unwrap())],
                None,
            )
            .await?;

        let raw = result
            .as_str()
            .ok_or_else(|| NeovimError::Api("Invalid read document result format".to_string()))?;
        let output: Result<String, NeovimError> = serde_json::from_str::<
            NvimExecuteLuaResult<String>,
        >(raw)
        .map_err(|e| NeovimError::Api(format!("Failed to parse read document result: {e}")))?
        .into();
        if let Ok(ref content) = output {
            debug!(
                context_id = context_id,
                "Read document: {} bytes",
                content.len()
            );
        }
        output
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_mode_value_preserves_unknown_modes() {
        let value = Value::Map(vec![
            (Value::from("mode"), Value::from("zy")),
            (Value::from("blocking"), Value::from(false)),
        ]);
        assert_eq!(
            parse_mode_value(&value).unwrap(),
            EditorMode {
                mode: "zy".to_string(),
                blocking: false,
            }
        );
        let blocking = Value::Map(vec![
            (Value::from("mode"), Value::from("r")),
            (Value::from("blocking"), Value::from(true)),
        ]);
        assert_eq!(
            parse_mode_value(&blocking).unwrap(),
            EditorMode {
                mode: "r".to_string(),
                blocking: true,
            }
        );
        assert!(parse_mode_value(&Value::Nil).is_err());
        assert!(
            parse_mode_value(&Value::Map(vec![(Value::from("mode"), Value::from("r"))])).is_err()
        );
    }

    #[tokio::test]
    async fn test_editor_mode_without_connection_reports_connection_error() {
        let client = NeovimClient::<Connection>::default();
        let error = client
            .get_editor_mode(Duration::from_millis(50))
            .await
            .unwrap_err();
        assert!(matches!(error, NeovimError::Connection(_)), "{error:?}");
    }

    #[tokio::test]
    async fn test_notification_tracker_basic() {
        let tracker = NotificationTracker::default();

        // Test recording a notification
        tracker
            .record_notification(
                "test_notification".to_string(),
                vec![Value::from("test_arg")],
            )
            .await;

        // Test waiting for the notification
        let result = tracker
            .wait_for_notification("test_notification", Duration::from_millis(100))
            .await;

        assert!(result.is_ok());
        let notification = result.unwrap();
        assert_eq!(notification.name, "test_notification");
        assert_eq!(notification.args.len(), 1);
        assert_eq!(notification.args[0].as_str().unwrap(), "test_arg");
    }

    #[tokio::test]
    async fn test_notification_tracker_timeout() {
        let tracker = NotificationTracker::default();

        // Test waiting for a notification that never comes (should timeout)
        let result = tracker
            .wait_for_notification("nonexistent_notification", Duration::from_millis(50))
            .await;

        assert!(result.is_err());
        let error = result.unwrap_err();
        assert!(matches!(error, NeovimError::Api(_)));
        assert!(
            error
                .to_string()
                .contains("Timeout waiting for notification")
        );
    }

    #[tokio::test]
    async fn test_notification_tracker_wait_then_send() {
        let tracker = NotificationTracker::default();

        // Spawn a task that will wait for a notification
        let wait_handle = tokio::spawn({
            let tracker = tracker.clone();
            async move {
                tracker
                    .wait_for_notification("test_async_notification", Duration::from_millis(500))
                    .await
            }
        });

        // Give the waiting task a moment to start waiting
        tokio::time::sleep(Duration::from_millis(10)).await;

        // Now send the notification
        tracker
            .record_notification(
                "test_async_notification".to_string(),
                vec![Value::from("async_test_arg")],
            )
            .await;

        // The waiting task should now receive the notification
        let result = wait_handle.await.unwrap();
        assert!(result.is_ok());
        let notification = result.unwrap();
        assert_eq!(notification.name, "test_async_notification");
        assert_eq!(notification.args.len(), 1);
        assert_eq!(notification.args[0].as_str().unwrap(), "async_test_arg");
    }

    #[tokio::test]
    async fn test_notification_cleanup_expired() {
        let tracker = NotificationTracker::default();

        // Record a notification with a modified timestamp (simulate old notification)
        let old_notification = Notification {
            name: "old_notification".to_string(),
            args: vec![Value::from("old_data")],
            timestamp: std::time::SystemTime::now()
                - Duration::from_secs(NOTIFICATION_EXPIRY_SECONDS + 1),
        };

        // Manually insert old notification to simulate existing data
        {
            let mut notifications = tracker.notifications.lock().await;
            notifications.push(old_notification);
        }

        // Record a fresh notification
        tracker
            .record_notification(
                "fresh_notification".to_string(),
                vec![Value::from("fresh_data")],
            )
            .await;

        // Check initial state
        let (count_before, _) = tracker.get_stats().await;
        assert_eq!(count_before, 2);

        // Trigger cleanup
        tracker.cleanup_expired_notifications().await;

        // Old notification should be removed, fresh one should remain
        let (count_after, _) = tracker.get_stats().await;
        assert_eq!(count_after, 1);

        // Verify the remaining notification is the fresh one
        let result = tracker
            .wait_for_notification("fresh_notification", Duration::from_millis(10))
            .await;
        assert!(result.is_ok());

        // Verify old notification is gone
        let result = tracker
            .wait_for_notification("old_notification", Duration::from_millis(10))
            .await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_notification_cleanup_excess() {
        let tracker = NotificationTracker::default();

        // Record more than MAX_STORED_NOTIFICATIONS
        for i in 0..(MAX_STORED_NOTIFICATIONS + 10) {
            tracker
                .record_notification(format!("notification_{}", i), vec![Value::from(i as i64)])
                .await;
        }

        // Get current count
        let (count, _) = tracker.get_stats().await;

        // Should be limited to MAX_STORED_NOTIFICATIONS due to automatic cleanup
        assert!(count <= MAX_STORED_NOTIFICATIONS);

        // The most recent notifications should still be available
        let result = tracker
            .wait_for_notification(
                &format!("notification_{}", MAX_STORED_NOTIFICATIONS + 9),
                Duration::from_millis(10),
            )
            .await;
        assert!(result.is_ok());
    }

    #[tokio::test]
    async fn test_notification_expiry_in_wait() {
        let tracker = NotificationTracker::default();

        // Create an expired notification manually
        let expired_notification = Notification {
            name: "expired_test".to_string(),
            args: vec![Value::from("expired_data")],
            timestamp: std::time::SystemTime::now()
                - Duration::from_secs(NOTIFICATION_EXPIRY_SECONDS + 1),
        };

        // Manually insert expired notification
        {
            let mut notifications = tracker.notifications.lock().await;
            notifications.push(expired_notification);
        }

        // wait_for_notification should not return expired notification
        let result = tracker
            .wait_for_notification("expired_test", Duration::from_millis(50))
            .await;

        // Should timeout because expired notification is ignored
        assert!(result.is_err());
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("Timeout waiting for notification")
        );
    }
    #[tokio::test]
    #[tracing_test::traced_test]
    async fn test_execute_lua_spans_never_record_the_payload() {
        const SECRET: &str = "SECRET_SENTINEL_7f1c";
        let client = NeovimClient::<Connection>::default();
        let _ = client.execute_lua(&format!("return '{SECRET}'")).await;
        let _ = client
            .execute_lua_with_args("return ...", vec![Value::from(SECRET)])
            .await;
        let _ = client
            .execute_lua_bounded(
                "return 1",
                vec![Value::from(SECRET)],
                Duration::from_millis(50),
            )
            .await;
        logs_assert(|lines: &[&str]| {
            if let Some(line) = lines.iter().find(|line| line.contains(SECRET)) {
                Err(format!("payload leaked into tracing output: {line}"))
            } else {
                Ok(())
            }
        });
    }
}
