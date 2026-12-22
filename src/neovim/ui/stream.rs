//! Ordered redraw stream owner (KTD2, KTD3).
//!
//! One [`UiRuntime`] belongs to a target experiment. It owns the mutable
//! processor, the bounded immutable frame history, a revision signal used by
//! condition waits, and a cancellation signal placed outside the experiment
//! operation lock so destroy and expiry can always wake a blocked wait.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex as StdMutex, MutexGuard};
use std::time::{Duration, Instant};

use serde_json::Value as JsonValue;
use tokio::sync::{broadcast, watch};
use tokio::task::JoinHandle;

use crate::neovim::client::Notification;

use super::grid::{Frame, GridError, UiProcessor};
use super::history::{FrameStore, HistoryError, UiState, WaitCondition, WaitEvent, WaitTracker};

pub struct UiRuntime {
    pub store: StdMutex<FrameStore>,
    processor: StdMutex<UiProcessor>,
    revision_tx: watch::Sender<u64>,
    revision_rx: watch::Receiver<u64>,
    consumer: StdMutex<Option<JoinHandle<()>>>,
    cancelled: AtomicBool,
    cancel_tx: watch::Sender<bool>,
    /// The size the currently attached UI requested.
    attached_width: StdMutex<u16>,
    attached_height: StdMutex<u16>,
    persistent: AtomicBool,
    source_lost: StdMutex<Option<String>>,
}

impl std::fmt::Debug for UiRuntime {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UiRuntime")
            .field("persistent", &self.persistent.load(Ordering::SeqCst))
            .finish()
    }
}

impl UiRuntime {
    pub fn new(
        session_id: impl Into<String>,
        experiment_id: impl Into<String>,
        width: u16,
        height: u16,
    ) -> std::sync::Arc<Self> {
        let store = FrameStore::new(session_id, experiment_id);
        let processor = UiProcessor::new(width.max(1), height.max(1), store.generation());
        let (revision_tx, revision_rx) = watch::channel(0u64);
        let (cancel_tx, _) = watch::channel(false);
        std::sync::Arc::new(Self {
            store: StdMutex::new(store),
            processor: StdMutex::new(processor),
            revision_tx,
            revision_rx,
            consumer: StdMutex::new(None),
            cancelled: AtomicBool::new(false),
            cancel_tx,
            attached_width: StdMutex::new(width.max(1)),
            attached_height: StdMutex::new(height.max(1)),
            persistent: AtomicBool::new(false),
            source_lost: StdMutex::new(None),
        })
    }

    pub fn set_persistent(&self, persistent: bool) {
        self.persistent.store(persistent, Ordering::SeqCst);
    }

    pub fn is_persistent(&self) -> bool {
        self.persistent.load(Ordering::SeqCst)
    }

    pub fn attached_size(&self) -> (u16, u16) {
        (
            *self
                .attached_width
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
            *self
                .attached_height
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        )
    }

    pub fn set_attached_size(&self, width: u16, height: u16) {
        *self
            .attached_width
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = width;
        *self
            .attached_height
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = height;
    }

    fn store_lock(&self) -> MutexGuard<'_, FrameStore> {
        self.store
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn processor_lock(&self) -> MutexGuard<'_, UiProcessor> {
        self.processor
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Prepare the processor for a fresh UI attachment. When
    /// `new_generation` is true (reattach after desynchronisation) the target
    /// generation advances and old references never resolve again. Sequence
    /// numbers otherwise continue so one-shot observers do not discard
    /// earlier baselines.
    pub fn prepare_attach(
        &self,
        width: u16,
        height: u16,
        new_generation: bool,
        reason: &str,
    ) -> (u64, u64) {
        let mut store = self.store_lock();
        let generation = if store.state() == UiState::Desynced {
            // `invalidate` already advanced the generation; the reattach
            // reuses that fresh generation for its first baseline frame.
            let generation = store.generation();
            store.begin_sync();
            let _ = reason;
            generation
        } else if new_generation {
            store.start_new_generation(reason)
        } else {
            store.generation()
        };
        store.begin_sync();
        let before_seq = store.last_seq();
        let mut processor = self.processor_lock();
        *processor =
            UiProcessor::with_start_seq(width.max(1), height.max(1), generation, before_seq + 1);
        self.set_attached_size(width.max(1), height.max(1));
        (generation, before_seq)
    }

    /// Reset the processor baseline for a new attachment without invalidating
    /// previously published frames (a temporary one-shot attachment).
    pub fn prepare_temporary_attach(&self, width: u16, height: u16) -> (u64, u64) {
        let mut store = self.store_lock();
        let generation = store.generation();
        let before_seq = store.last_seq();
        store.begin_sync();
        let mut processor = self.processor_lock();
        *processor =
            UiProcessor::with_start_seq(width.max(1), height.max(1), generation, before_seq + 1);
        self.set_attached_size(width.max(1), height.max(1));
        (generation, before_seq)
    }

    /// Apply one `redraw` notification to the shared processor and publish
    /// every complete frame it produced. Returns the published frames.
    pub fn apply_notification(
        &self,
        args: &[rmpv::Value],
    ) -> Result<Vec<std::sync::Arc<Frame>>, GridError> {
        let frames = {
            let mut processor = self.processor_lock();
            processor.apply_notification(args)?
        };
        let mut published = Vec::with_capacity(frames.len());
        let mut failure: Option<HistoryError> = None;
        {
            let mut store = self.store_lock();
            for frame in frames {
                match store.publish(frame) {
                    Ok(frame) => published.push(frame),
                    Err(error) => {
                        failure = Some(error);
                        break;
                    }
                }
            }
        }
        if let Some(error) = failure {
            match error {
                HistoryError::OutOfOrder { .. } | HistoryError::InvalidParams(_) => {
                    // A malformed processor frame is a stream error.
                    self.invalidate_frame_store(error.code());
                    return Err(GridError::MalformedEvent(error.message()));
                }
                _ => {}
            }
        }
        if !published.is_empty() {
            self.publish_revision();
        }
        Ok(published)
    }

    pub fn publish_revision(&self) {
        self.revision_tx
            .send_modify(|value| *value = value.wrapping_add(1));
    }

    pub fn subscribe_revision(&self) -> watch::Receiver<u64> {
        self.revision_rx.clone()
    }

    pub fn revision(&self) -> u64 {
        *self.revision_rx.borrow()
    }

    /// Mark the history desynchronised when deltas were dropped or invalid.
    pub fn invalidate_frame_store(&self, reason: &str) -> u64 {
        let generation = {
            let mut store = self.store_lock();
            store.invalidate(reason)
        };
        self.publish_revision();
        generation
    }

    pub fn invalidate(&self, reason: &str) -> u64 {
        self.invalidate_frame_store(reason)
    }

    /// Mark the observation source (for example a terminal window) as gone.
    /// Waiters report source loss instead of treating missing text as absence.
    pub fn mark_source_lost(&self, reason: impl Into<String>) {
        *self
            .source_lost
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(reason.into());
        self.publish_revision();
    }

    pub fn source_lost_reason(&self) -> Option<String> {
        self.source_lost
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Publish a frame produced outside the redraw consumer (a terminal
    /// snapshot). When `force` is false an identical latest frame is reused so
    /// repeated static reads never consume bounded history.
    pub fn publish_external(
        &self,
        frame: Frame,
        force: bool,
    ) -> Result<(std::sync::Arc<Frame>, bool), HistoryError> {
        let mut store = self.store_lock();
        if store.state() == UiState::Closed {
            return Err(HistoryError::Closed);
        }
        if !force
            && let Ok(latest) = store.latest()
            && latest.content_eq(&frame)
        {
            return Ok((latest, false));
        }
        let published = store.publish(frame)?;
        drop(store);
        self.publish_revision();
        Ok((published, true))
    }

    /// Install a background task consuming a redraw broadcast subscription.
    pub fn spawn_redraw_consumer(
        self: &std::sync::Arc<Self>,
        mut receiver: broadcast::Receiver<Notification>,
    ) {
        let runtime = std::sync::Arc::clone(self);
        let handle = tokio::spawn(async move {
            loop {
                if runtime.is_cancelled() {
                    break;
                }
                match receiver.recv().await {
                    Ok(notification) => {
                        if let Err(error) = runtime.apply_notification(&notification.args) {
                            runtime.invalidate(&format!(
                                "invalid primary grid delta: {}",
                                error.message()
                            ));
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(skipped)) => {
                        runtime.invalidate(&format!(
                            "redraw queue overflow: {skipped} notification batches were dropped; reattach required"
                        ));
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
        });
        *self
            .consumer
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(handle);
    }

    pub fn stop_consumer(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
        let _ = self.cancel_tx.send(true);
        if let Some(handle) = self
            .consumer
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
        {
            handle.abort();
        }
    }

    /// Mark the runtime as cancelled for waits and consumers (destroy/expiry).
    pub fn cancel_waits(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
        let _ = self.cancel_tx.send(true);
    }

    pub fn reset_cancellation(&self) {
        self.cancelled.store(false, Ordering::SeqCst);
        let _ = self.cancel_tx.send(false);
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }

    pub fn subscribe_cancel(&self) -> watch::Receiver<bool> {
        self.cancel_tx.subscribe()
    }

    pub fn close(&self) {
        self.cancel_waits();
        if let Some(handle) = self
            .consumer
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
        {
            handle.abort();
        }
        let mut store = self.store_lock();
        store.close();
        self.publish_revision();
    }

    pub fn latest(&self) -> Result<std::sync::Arc<Frame>, HistoryError> {
        self.store_lock().latest()
    }

    pub fn get(&self, frame_id: &str) -> Result<std::sync::Arc<Frame>, HistoryError> {
        self.store_lock().get(frame_id)
    }

    pub fn diff(
        &self,
        base: &str,
        target: Option<&str>,
    ) -> Result<super::history::ScreenDiff, HistoryError> {
        self.store_lock().diff(base, target)
    }

    pub fn page(
        &self,
        frame_id: Option<&str>,
        cursor: usize,
        limit: Option<usize>,
        max_bytes: Option<usize>,
    ) -> Result<JsonValue, HistoryError> {
        self.store_lock().page(frame_id, cursor, limit, max_bytes)
    }

    /// Wait until a complete frame of the requested dimensions is published
    /// with sequence greater than `after_seq`. Intermediate frames are checked
    /// in order; an old-size flush cannot satisfy a resize request (T097).
    pub async fn wait_for_frame(
        &self,
        after_seq: u64,
        width: Option<u16>,
        height: Option<u16>,
        deadline: Instant,
    ) -> Result<std::sync::Arc<Frame>, WaitFrameError> {
        let mut revision = self.subscribe_revision();
        let mut cancel = self.subscribe_cancel();
        loop {
            if *cancel.borrow() || self.is_cancelled() {
                return Err(WaitFrameError::Cancelled);
            }
            {
                let store = self.store_lock();
                if store.state() == UiState::Closed {
                    return Err(WaitFrameError::Closed);
                }
                if let Ok(frame) = store.latest()
                    && frame.seq > after_seq
                    && width.is_none_or(|expected| frame.width == expected)
                    && height.is_none_or(|expected| frame.height == expected)
                {
                    return Ok(frame);
                }
            }
            let now = Instant::now();
            if now >= deadline {
                return Err(WaitFrameError::Timeout);
            }
            let remaining = deadline.saturating_duration_since(now);
            let sleep = remaining.min(Duration::from_millis(10));
            tokio::select! {
                _ = tokio::time::sleep(sleep) => {}
                changed = revision.changed() => {
                    if changed.is_err() { return Err(WaitFrameError::Closed); }
                }
                changed = cancel.changed() => {
                    if changed.is_err() || *cancel.borrow() {
                        return Err(WaitFrameError::Cancelled);
                    }
                }
            }
        }
    }

    /// Wait for a screen condition using the pure [`WaitTracker`], evaluating
    /// every retained frame in order and reporting timeout, resynchronisation,
    /// cancellation and the last trusted frame separately.
    pub async fn wait_for_condition(
        self: &std::sync::Arc<Self>,
        condition: WaitCondition,
        text: Option<String>,
        since: Option<std::sync::Arc<Frame>>,
        timeout_ms: u64,
        idle_ms: u64,
    ) -> WaitEvent {
        let generation = self.store_lock().generation();
        let tracker = match WaitTracker::new(condition, text, timeout_ms, idle_ms, 0, generation) {
            Ok(tracker) => tracker,
            Err(error) => return WaitEvent::Error(error),
        };
        self.run_wait_tracker(condition, tracker, since, timeout_ms, idle_ms)
            .await
    }

    /// Wait using a caller-supplied frame predicate (region-scoped literal or
    /// regular-expression matching) while keeping the same frame ordering,
    /// timeout, idle, cancellation and source-loss semantics.
    pub async fn wait_for_condition_matching(
        self: &std::sync::Arc<Self>,
        condition: WaitCondition,
        since: Option<std::sync::Arc<Frame>>,
        timeout_ms: u64,
        idle_ms: u64,
        predicate: std::sync::Arc<dyn Fn(&Frame) -> bool + Send + Sync>,
    ) -> WaitEvent {
        let generation = self.store_lock().generation();
        let tracker =
            WaitTracker::new_with_matcher(condition, timeout_ms, idle_ms, 0, generation, predicate);
        self.run_wait_tracker(condition, tracker, since, timeout_ms, idle_ms)
            .await
    }

    async fn run_wait_tracker(
        self: &std::sync::Arc<Self>,
        condition: WaitCondition,
        mut tracker: WaitTracker,
        since: Option<std::sync::Arc<Frame>>,
        _timeout_ms: u64,
        idle_ms: u64,
    ) -> WaitEvent {
        let started = Instant::now();
        let generation = tracker.initial_generation;
        if let Some(reason) = self.source_lost_reason()
            && condition == WaitCondition::TextAbsent
        {
            return WaitEvent::SourceLost {
                condition,
                last_frame: self.store_lock().latest().ok(),
                reason,
            };
        }
        let current = match self.store_lock().latest() {
            Ok(frame) => Some(frame),
            Err(HistoryError::NoFrame) => None,
            Err(HistoryError::DesyncRequired(reason)) => {
                return WaitEvent::ResyncRequired {
                    condition,
                    last_frame: None,
                    reason,
                };
            }
            Err(HistoryError::Closed) => {
                return WaitEvent::Cancelled {
                    condition,
                    last_frame: None,
                };
            }
            Err(_) => None,
        };
        let mut last_seq = current.as_ref().map(|frame| frame.seq).unwrap_or(0);
        if let Some(event) = tracker.arm(current, since, 0) {
            match event {
                WaitEvent::Continue => {}
                other => return other,
            }
        }
        let mut revision = self.subscribe_revision();
        let mut cancel = self.subscribe_cancel();
        let mut current_generation = generation;
        loop {
            if *cancel.borrow() || self.is_cancelled() {
                return WaitEvent::Cancelled {
                    condition,
                    last_frame: tracker.last_frame().cloned(),
                };
            }
            if self.source_lost_reason().is_some() && condition == WaitCondition::TextAbsent {
                return WaitEvent::SourceLost {
                    condition,
                    last_frame: tracker.last_frame().cloned(),
                    reason: self.source_lost_reason().unwrap_or_default(),
                };
            }
            let elapsed_ms = started.elapsed().as_millis() as u64;
            {
                let store = self.store_lock();
                if store.generation() != current_generation {
                    return WaitEvent::ResyncRequired {
                        condition,
                        last_frame: tracker.last_frame().cloned(),
                        reason: "target generation changed while waiting".to_string(),
                    };
                }
                match store.state() {
                    UiState::Desynced => {
                        return WaitEvent::ResyncRequired {
                            condition,
                            last_frame: tracker.last_frame().cloned(),
                            reason: store
                                .desync_reason
                                .clone()
                                .unwrap_or_else(|| "lost frames".to_string()),
                        };
                    }
                    UiState::Closed => {
                        return WaitEvent::Cancelled {
                            condition,
                            last_frame: tracker.last_frame().cloned(),
                        };
                    }
                    _ => {}
                }
                let frames = store.frames_after(current_generation, last_seq);
                drop(store);
                for frame in frames {
                    last_seq = last_seq.max(frame.seq);
                    match tracker.on_frame(frame, elapsed_ms) {
                        WaitEvent::Continue => {}
                        other => return other,
                    }
                }
            }
            match tracker.on_tick(elapsed_ms) {
                WaitEvent::Continue => {}
                other => return other,
            }
            let tick_sleep = if condition == WaitCondition::Idle && idle_ms > 0 {
                Duration::from_millis(idle_ms.clamp(1, 10))
            } else {
                Duration::from_millis(5)
            };
            tokio::select! {
                _ = tokio::time::sleep(tick_sleep) => {}
                changed = revision.changed() => {
                    if changed.is_err() {
                        return WaitEvent::Cancelled {
                            condition,
                            last_frame: tracker.last_frame().cloned(),
                        };
                    }
                }
                changed = cancel.changed() => {
                    if changed.is_err() || *cancel.borrow() {
                        return WaitEvent::Cancelled {
                            condition,
                            last_frame: tracker.last_frame().cloned(),
                        };
                    }
                }
            }
            current_generation = self.store_lock().generation();
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WaitFrameError {
    Timeout,
    Cancelled,
    Closed,
}

impl WaitFrameError {
    pub fn code(&self) -> &'static str {
        match self {
            WaitFrameError::Timeout => "timeout",
            WaitFrameError::Cancelled => "cancelled",
            WaitFrameError::Closed => "closed",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    fn s(text: &str) -> rmpv::Value {
        rmpv::Value::from(text)
    }
    fn i(value: i64) -> rmpv::Value {
        rmpv::Value::from(value)
    }
    fn ev(name: &str, payloads: &[Vec<rmpv::Value>]) -> rmpv::Value {
        let mut items = vec![s(name)];
        for payload in payloads {
            items.push(rmpv::Value::Array(payload.clone()));
        }
        rmpv::Value::Array(items)
    }
    fn redraw(events: Vec<rmpv::Value>) -> Vec<rmpv::Value> {
        vec![rmpv::Value::Array(events)]
    }
    fn cell(text: &str) -> rmpv::Value {
        rmpv::Value::Array(vec![s(text)])
    }
    fn grid_line(row: i64, col: i64, cells: Vec<rmpv::Value>) -> rmpv::Value {
        ev(
            "grid_line",
            &[vec![
                i(1),
                i(row),
                i(col),
                rmpv::Value::Array(cells),
                rmpv::Value::Boolean(false),
            ]],
        )
    }
    fn flush() -> rmpv::Value {
        ev("flush", &[])
    }

    #[test]
    fn t010_three_batches_publish_no_partial_frame_before_flush() {
        let runtime = UiRuntime::new("sess", "exp", 20, 2);
        runtime.prepare_attach(20, 2, false, "test");
        let batch1 = redraw(vec![grid_line(0, 0, vec![cell("A"), cell("B")])]);
        let batch2 = redraw(vec![grid_line(0, 2, vec![cell("C")])]);
        assert!(runtime.apply_notification(&batch1).unwrap().is_empty());
        assert!(runtime.apply_notification(&batch2).unwrap().is_empty());
        assert!(runtime.latest().is_err());
        let batch3 = redraw(vec![flush()]);
        let frames = runtime.apply_notification(&batch3).unwrap();
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0].lines[0], "ABC");
        assert_eq!(frames[0].seq, 1);
    }

    #[test]
    fn t011_two_flushes_in_one_notification_keep_two_ordered_frames() {
        let runtime = UiRuntime::new("sess", "exp", 20, 2);
        runtime.prepare_attach(20, 2, false, "test");
        let args = redraw(vec![
            grid_line(0, 0, vec![cell("one")]),
            flush(),
            grid_line(0, 0, vec![cell("two")]),
            flush(),
        ]);
        let frames = runtime.apply_notification(&args).unwrap();
        assert_eq!(frames.len(), 2);
        assert_eq!(frames[0].seq, 1);
        assert_eq!(frames[1].seq, 2);
        assert_eq!(frames[0].lines[0], "one");
        assert_eq!(frames[1].lines[0], "two");
    }

    #[tokio::test]
    async fn t011b_redraw_consumer_publishes_partial_batches_only_after_flush_in_order() {
        let runtime = UiRuntime::new("sess", "exp", 20, 2);
        let (_generation, before_seq) = runtime.prepare_attach(20, 2, false, "test");
        let (sender, receiver) = broadcast::channel(8);
        runtime.spawn_redraw_consumer(receiver);
        let notification = |args: Vec<rmpv::Value>| Notification {
            name: "redraw".to_string(),
            args,
            timestamp: std::time::SystemTime::now(),
        };
        sender
            .send(notification(redraw(vec![
                grid_line(0, 0, vec![cell("A"), cell("B")]),
                grid_line(1, 0, vec![cell("X"), cell("Y")]),
            ])))
            .unwrap();
        sender
            .send(notification(redraw(vec![
                grid_line(0, 1, vec![cell("C")]),
                grid_line(1, 1, vec![cell("Z")]),
            ])))
            .unwrap();
        // Waiting a bounded window confirms the consumer processed the partial
        // updates without publishing a frame before flush.
        let no_frame = runtime
            .wait_for_frame(
                before_seq,
                Some(20),
                Some(2),
                Instant::now() + Duration::from_millis(80),
            )
            .await;
        assert_eq!(no_frame.unwrap_err(), WaitFrameError::Timeout);

        sender.send(notification(redraw(vec![flush()]))).unwrap();
        let frame = runtime
            .wait_for_frame(
                before_seq,
                Some(20),
                Some(2),
                Instant::now() + Duration::from_millis(500),
            )
            .await
            .unwrap();
        assert_eq!(frame.lines[0], "AC");
        assert_eq!(frame.lines[1], "XZ");
        assert_eq!(frame.seq, 1);
        runtime.stop_consumer();
    }

    #[tokio::test]
    async fn t011c_stop_consumer_ends_redraw_subscription_without_residual_consumer() {
        let runtime = UiRuntime::new("sess", "exp", 20, 2);
        let (_generation, before_seq) = runtime.prepare_attach(20, 2, false, "test");
        let (sender, receiver) = broadcast::channel(8);
        runtime.spawn_redraw_consumer(receiver);
        let notification = |args: Vec<rmpv::Value>| Notification {
            name: "redraw".to_string(),
            args,
            timestamp: std::time::SystemTime::now(),
        };
        sender
            .send(notification(redraw(vec![
                grid_line(0, 0, vec![cell("ONE")]),
                flush(),
            ])))
            .unwrap();
        let first = runtime
            .wait_for_frame(
                before_seq,
                Some(20),
                Some(2),
                Instant::now() + Duration::from_millis(500),
            )
            .await
            .unwrap();
        assert_eq!(first.seq, 1);
        assert_eq!(first.lines[0], "ONE");

        runtime.stop_consumer();
        let revision = runtime.revision();
        sender
            .send(notification(redraw(vec![
                grid_line(0, 0, vec![cell("TWO")]),
                flush(),
            ])))
            .unwrap();
        let no_frame = runtime
            .wait_for_frame(
                first.seq,
                Some(20),
                Some(2),
                Instant::now() + Duration::from_millis(80),
            )
            .await;
        assert_eq!(no_frame.unwrap_err(), WaitFrameError::Cancelled);
        assert_eq!(
            runtime.revision(),
            revision,
            "stopped consumer must not publish further frames"
        );
        assert_eq!(runtime.latest().unwrap().seq, 1);
    }

    #[tokio::test]
    async fn t012_first_frame_arriving_before_attach_response_is_readable() {
        let runtime = UiRuntime::new("sess", "exp", 20, 2);
        let (_generation, before_seq) = runtime.prepare_attach(20, 2, false, "test");
        // The notification is processed before the caller awaits the attach
        // response / first-frame wait.
        let args = redraw(vec![grid_line(0, 0, vec![cell("EARLY")]), flush()]);
        runtime.apply_notification(&args).unwrap();
        let frame = runtime
            .wait_for_frame(
                before_seq,
                Some(20),
                Some(2),
                Instant::now() + Duration::from_millis(100),
            )
            .await
            .unwrap();
        assert_eq!(frame.lines[0], "EARLY");
    }

    #[tokio::test]
    async fn t013_delayed_first_frame_waits_without_fixed_sleep() {
        let runtime = UiRuntime::new("sess", "exp", 20, 2);
        let (_generation, before_seq) = runtime.prepare_attach(20, 2, false, "test");
        let runtime_for_task = std::sync::Arc::clone(&runtime);
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(120)).await;
            let args = redraw(vec![grid_line(0, 0, vec![cell("DELAYED")]), flush()]);
            runtime_for_task.apply_notification(&args).unwrap();
        });
        let started = Instant::now();
        let frame = runtime
            .wait_for_frame(
                before_seq,
                Some(20),
                Some(2),
                started + Duration::from_millis(800),
            )
            .await
            .unwrap();
        assert_eq!(frame.lines[0], "DELAYED");
        assert!(started.elapsed() >= Duration::from_millis(100));
    }

    #[tokio::test]
    async fn t017_invalidation_requires_new_generation_and_rejects_old_refs() {
        let runtime = UiRuntime::new("sess", "exp", 20, 2);
        let (_g, before) = runtime.prepare_attach(20, 2, false, "test");
        runtime
            .apply_notification(&redraw(vec![grid_line(0, 0, vec![cell("old")]), flush()]))
            .unwrap();
        let old = runtime
            .wait_for_frame(
                before,
                Some(20),
                Some(2),
                Instant::now() + Duration::from_millis(50),
            )
            .await
            .unwrap();
        let old_id = old.frame_id.clone();
        runtime.invalidate("redraw queue overflow: dropped batches");
        assert_eq!(runtime.get(&old_id).unwrap_err().code(), "stale_generation");
        // Reading during desynchronisation fails rather than returning the
        // last frame as if it were current.
        assert!(runtime.latest().is_err());
        let (_generation, before_new) =
            runtime.prepare_attach(20, 2, true, "reattach after overflow");
        let frames = runtime
            .apply_notification(&redraw(vec![grid_line(0, 0, vec![cell("new")]), flush()]))
            .unwrap();
        assert_eq!(frames[0].generation, 2);
        let new = runtime
            .wait_for_frame(
                before_new,
                Some(20),
                Some(2),
                Instant::now() + Duration::from_millis(50),
            )
            .await
            .unwrap();
        assert!(new.seq > 0);
        assert_eq!(runtime.get(&old_id).unwrap_err().code(), "stale_generation");
        assert!(runtime.get(&new.frame_id).is_ok());
    }

    #[tokio::test]
    async fn t014_cancellation_wakes_frame_waits_and_no_frame_means_timeout() {
        let runtime = UiRuntime::new("sess", "exp", 20, 2);
        let (_g, before) = runtime.prepare_attach(20, 2, false, "test");
        let runtime_for_task = std::sync::Arc::clone(&runtime);
        let handle = tokio::spawn(async move {
            runtime_for_task
                .wait_for_frame(before, None, None, Instant::now() + Duration::from_secs(5))
                .await
        });
        tokio::time::sleep(Duration::from_millis(30)).await;
        runtime.cancel_waits();
        let result = handle.await.unwrap();
        assert_eq!(result.unwrap_err(), WaitFrameError::Cancelled);

        let runtime2 = UiRuntime::new("sess2", "exp2", 20, 2);
        let (_g2, before2) = runtime2.prepare_attach(20, 2, false, "test");
        let broke = runtime2
            .wait_for_frame(
                before2,
                None,
                None,
                Instant::now() + Duration::from_millis(60),
            )
            .await;
        assert_eq!(broke.unwrap_err(), WaitFrameError::Timeout);
    }

    fn terminal_frame(lines: &[&str], cursor_col: u16, source: &str) -> Frame {
        Frame {
            frame_id: String::new(),
            seq: 0,
            generation: 0,
            width: 20,
            height: 2,
            lines: lines.iter().map(|line| line.to_string()).collect(),
            raw_lines: lines.iter().map(|line| format!("{line:<20}")).collect(),
            cursor: super::super::grid::Cursor {
                row: 0,
                col: cursor_col,
            },
            mode: "normal".to_string(),
            cells: Vec::new(),
            source: source.to_string(),
            basis: "test terminal frame".to_string(),
            cursor_available: true,
            columns_source: "vt".to_string(),
            colors: None,
        }
    }

    #[tokio::test]
    async fn a1_delayed_match_returns_hit_frame_and_source_loss_is_not_absence() {
        let runtime = UiRuntime::new("sess", "exp", 20, 2);
        runtime
            .publish_external(terminal_frame(&["boot"], 0, "pty"), false)
            .unwrap();
        let waiting = std::sync::Arc::clone(&runtime);
        let handle = tokio::spawn(async move {
            waiting
                .wait_for_condition(
                    WaitCondition::TextPresent,
                    Some("READY".to_string()),
                    None,
                    1000,
                    0,
                )
                .await
        });
        tokio::time::sleep(Duration::from_millis(30)).await;
        let published = runtime
            .publish_external(terminal_frame(&["READY now"], 5, "pty"), true)
            .unwrap()
            .0;
        let event = handle.await.unwrap();
        match event {
            WaitEvent::Matched { frame, .. } => {
                assert_eq!(frame.frame_id, published.frame_id);
                assert_eq!(frame.lines[0], "READY now");
            }
            other => panic!("expected matched frame, got {other:?}"),
        }

        // Waiting for text to disappear when the source dies reports source
        // loss rather than committing absence.
        let runtime2 = UiRuntime::new("sess", "exp2", 20, 2);
        runtime2
            .publish_external(terminal_frame(&["STILL HERE"], 0, "pty"), true)
            .unwrap();
        let waiting = std::sync::Arc::clone(&runtime2);
        let handle = tokio::spawn(async move {
            waiting
                .wait_for_condition(
                    WaitCondition::TextAbsent,
                    Some("STILL HERE".to_string()),
                    None,
                    2000,
                    0,
                )
                .await
        });
        tokio::time::sleep(Duration::from_millis(30)).await;
        runtime2.mark_source_lost("terminal window closed");
        match handle.await.unwrap() {
            WaitEvent::SourceLost { reason, .. } => {
                assert!(reason.contains("closed"));
            }
            other => panic!("expected source loss, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn a2_static_publishes_reuse_refs_and_forced_refresh_matches() {
        let runtime = UiRuntime::new("sess", "exp", 20, 2);
        let (first, changed) = runtime
            .publish_external(terminal_frame(&["static"], 0, "pty"), false)
            .unwrap();
        assert!(changed);
        let (second, changed) = runtime
            .publish_external(terminal_frame(&["static"], 0, "pty"), false)
            .unwrap();
        assert!(!changed);
        assert_eq!(first.frame_id, second.frame_id);
        assert_eq!(runtime.store.lock().unwrap().len(), 1);

        let waiting_runtime = std::sync::Arc::clone(&runtime);
        let handle = tokio::spawn(async move {
            waiting_runtime
                .wait_for_condition(WaitCondition::NextRefresh, None, None, 1000, 0)
                .await
        });
        tokio::time::sleep(Duration::from_millis(20)).await;
        let (forced, changed) = runtime
            .publish_external(terminal_frame(&["static"], 0, "pty"), true)
            .unwrap();
        assert!(changed);
        assert!(forced.seq > first.seq);
        assert!(matches!(handle.await.unwrap(), WaitEvent::Matched { .. }));
        assert_eq!(runtime.store.lock().unwrap().len(), 2);
    }

    #[tokio::test]
    async fn a3_idle_wait_waits_full_quiet_window_from_last_refresh() {
        let runtime = UiRuntime::new("sess", "exp", 20, 2);
        runtime
            .publish_external(terminal_frame(&["one"], 0, "pty"), false)
            .unwrap();
        let waiter = std::sync::Arc::clone(&runtime);
        let started = Instant::now();
        let handle = tokio::spawn(async move {
            waiter
                .wait_for_condition(WaitCondition::Idle, None, None, 2000, 200)
                .await
        });
        tokio::time::sleep(Duration::from_millis(80)).await;
        runtime
            .publish_external(terminal_frame(&["two"], 0, "pty"), true)
            .unwrap();
        match handle.await.unwrap() {
            WaitEvent::Matched { elapsed_ms, .. } => {
                assert!(
                    started.elapsed() >= Duration::from_millis(240),
                    "elapsed {elapsed_ms} ms must include the reset quiet window"
                );
                assert!(elapsed_ms >= 240);
            }
            other => panic!("expected idle match, got {other:?}"),
        }
    }

    #[test]
    fn u4_prepare_attach_clears_attribute_state_and_color_only_publish_is_kept() {
        use std::collections::BTreeMap;

        use crate::neovim::ui::grid::{DefaultColors, FrameColors, HighlightAttr};

        let runtime = UiRuntime::new("sess", "exp", 10, 2);
        runtime.prepare_temporary_attach(10, 2);
        let map = |fields: &[(&str, rmpv::Value)]| {
            rmpv::Value::Map(
                fields
                    .iter()
                    .map(|(key, value)| (rmpv::Value::from(*key), value.clone()))
                    .collect(),
            )
        };
        let cell_hl = |text: &str, hl: i64| rmpv::Value::Array(vec![s(text), i(hl)]);
        let define = ev(
            "hl_attr_define",
            &[vec![
                i(7),
                map(&[("foreground", i(0xff0000))]),
                map(&[]),
                map(&[]),
            ]],
        );
        let defaults = ev(
            "default_colors_set",
            &[vec![i(1), i(2), i(3), i(-1), i(-1)]],
        );
        let frames = runtime
            .apply_notification(&redraw(vec![
                defaults,
                define,
                grid_line(0, 0, vec![cell_hl("A", 7)]),
                flush(),
            ]))
            .unwrap();
        let colors = frames[0].colors.as_ref().unwrap();
        assert_eq!(colors.attributes[&7].foreground, Some(0xff0000));

        // Reattaching starts a fresh processor generation without old attrs.
        runtime.prepare_temporary_attach(10, 2);
        let frames = runtime
            .apply_notification(&redraw(vec![
                grid_line(0, 0, vec![cell_hl("A", 7)]),
                flush(),
            ]))
            .unwrap();
        let colors = frames[0].colors.as_ref().unwrap();
        assert!(!colors.complete);
        assert_eq!(colors.missing_ids, vec![7]);
        assert!(colors.attributes.is_empty());
        assert!(colors.default_colors.is_none());

        // A color-only external change is published instead of reusing the
        // latest text-identical terminal frame.
        let runtime = UiRuntime::new("sess2", "exp2", 20, 2);
        let mut first_frame = terminal_frame(&["static"], 0, "pty");
        first_frame.colors = Some(FrameColors {
            default_colors: Some(DefaultColors {
                foreground: Some(0xffffff),
                background: Some(0x000000),
                ..Default::default()
            }),
            attributes: BTreeMap::new(),
            group_to_attr: BTreeMap::new(),
            complete: true,
            missing_ids: Vec::new(),
            reason: None,
            warnings: Vec::new(),
        });
        let mut second_frame = first_frame.clone();
        second_frame.colors.as_mut().unwrap().attributes.insert(
            1,
            HighlightAttr {
                foreground: Some(0xff0000),
                ..Default::default()
            },
        );
        let (first, published) = runtime.publish_external(first_frame, false).unwrap();
        assert!(published);
        let (second, published) = runtime.publish_external(second_frame, false).unwrap();
        assert!(published, "color-only change must publish a new frame");
        assert_ne!(first.frame_id, second.frame_id);
        assert_eq!(runtime.store.lock().unwrap().len(), 2);
    }
}
