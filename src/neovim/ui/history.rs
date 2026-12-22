//! Bounded screen history, diffing and condition waits (KTD3, KTD4, R2-R4).
//!
//! Each frame reference is bound to the MCP session, target experiment,
//! generation and monotonic frame sequence. Readers never advance a shared
//! baseline: a diff names both its frames explicitly, and evicted or stale
//! references fail instead of silently resolving to the latest frame.

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::grid::{Frame, MAX_GRID_COLS, MAX_GRID_ROWS};

/// Maximum retained frames per history.
pub const MAX_HISTORY_FRAMES: usize = 32;
/// Maximum retained frame bytes per history.
pub const MAX_HISTORY_BYTES: usize = 16 * 1024 * 1024;
/// Default result budget for one text response (KTD3).
pub const MAX_TEXT_BYTES: usize = 256 * 1024;
/// Tombstones retained to distinguish evicted references from unknown ones.
const MAX_TOMBSTONES: usize = 512;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HistoryError {
    UnknownFrame(String),
    Evicted(String),
    CrossSession(String),
    CrossExperiment(String),
    FutureStep(String),
    StaleGeneration(String),
    NoFrame,
    DesyncRequired(String),
    Closed,
    EmptyText,
    FrameTooLarge { bytes: usize, limit: usize },
    OutOfOrder { seq: u64, last: u64 },
    InvalidParams(String),
}

impl HistoryError {
    pub fn code(&self) -> &'static str {
        match self {
            HistoryError::UnknownFrame(_) => "unknown_frame",
            HistoryError::Evicted(_) => "frame_evicted",
            HistoryError::CrossSession(_) => "cross_session_frame",
            HistoryError::CrossExperiment(_) => "cross_experiment_frame",
            HistoryError::FutureStep(_) => "future_frame",
            HistoryError::StaleGeneration(_) => "stale_generation",
            HistoryError::NoFrame => "no_frame",
            HistoryError::DesyncRequired(_) => "resync_required",
            HistoryError::Closed => "experiment_closed",
            HistoryError::EmptyText => "empty_text",
            HistoryError::FrameTooLarge { .. } => "frame_too_large",
            HistoryError::OutOfOrder { .. } => "out_of_order_frame",
            HistoryError::InvalidParams(_) => "invalid_params",
        }
    }

    pub fn message(&self) -> String {
        match self {
            HistoryError::UnknownFrame(id) => format!("unknown frame reference: {id}"),
            HistoryError::Evicted(id) => {
                format!("frame reference {id} was evicted from bounded history")
            }
            HistoryError::CrossSession(id) => {
                format!("frame reference {id} belongs to another MCP session")
            }
            HistoryError::CrossExperiment(id) => {
                format!("frame reference {id} belongs to another experiment")
            }
            HistoryError::FutureStep(id) => {
                format!("frame reference {id} names a frame that has not been observed")
            }
            HistoryError::StaleGeneration(id) => {
                format!(
                    "frame reference {id} belongs to a stale target generation; rebuild the baseline"
                )
            }
            HistoryError::NoFrame => "no complete frame is available yet".to_string(),
            HistoryError::DesyncRequired(reason) => {
                format!("screen is desynchronised ({reason}); rebuild the baseline")
            }
            HistoryError::Closed => "the experiment is closed and its frames are gone".to_string(),
            HistoryError::EmptyText => "text condition must not be empty".to_string(),
            HistoryError::FrameTooLarge { bytes, limit } => {
                format!("frame payload is {bytes} bytes, exceeding the {limit} byte limit")
            }
            HistoryError::OutOfOrder { seq, last } => {
                format!("frame sequence {seq} does not follow {last}")
            }
            HistoryError::InvalidParams(message) => message.clone(),
        }
    }

    pub fn to_json(&self) -> Value {
        json!({
            "error_type": self.code(),
            "message": self.message(),
            "resync_required": matches!(self, HistoryError::DesyncRequired(_) | HistoryError::StaleGeneration(_)),
        })
    }
}

impl std::fmt::Display for HistoryError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code(), self.message())
    }
}

impl std::error::Error for HistoryError {}

/// Frame state machine (KTD3). Any state can enter `Closed`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UiState {
    Unattached,
    Syncing,
    Readable,
    Desynced,
    Closed,
}

impl UiState {
    pub fn as_str(self) -> &'static str {
        match self {
            UiState::Unattached => "unattached",
            UiState::Syncing => "syncing",
            UiState::Readable => "readable",
            UiState::Desynced => "desynced",
            UiState::Closed => "closed",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StaleReason {
    Evicted,
    GenerationInvalidated,
    Closed,
}

impl StaleReason {
    fn into_error(self, id: &str) -> HistoryError {
        match self {
            StaleReason::Evicted => HistoryError::Evicted(id.to_string()),
            StaleReason::GenerationInvalidated => HistoryError::StaleGeneration(id.to_string()),
            StaleReason::Closed => HistoryError::Closed,
        }
    }
}

/// Bounded frame history belonging to one experiment inside one MCP session.
pub struct FrameStore {
    session_id: String,
    experiment_id: String,
    generation: u64,
    state: UiState,
    frames: VecDeque<Arc<Frame>>,
    active: HashMap<String, Arc<Frame>>,
    stale: HashMap<String, StaleReason>,
    stale_order: VecDeque<String>,
    bytes: usize,
    max_frames: usize,
    max_bytes: usize,
    last_seq: u64,
    pub desync_reason: Option<String>,
}

impl FrameStore {
    pub fn new(session_id: impl Into<String>, experiment_id: impl Into<String>) -> Self {
        Self {
            session_id: session_id.into(),
            experiment_id: experiment_id.into(),
            generation: 1,
            state: UiState::Unattached,
            frames: VecDeque::new(),
            active: HashMap::new(),
            stale: HashMap::new(),
            stale_order: VecDeque::new(),
            bytes: 0,
            max_frames: MAX_HISTORY_FRAMES,
            max_bytes: MAX_HISTORY_BYTES,
            last_seq: 0,
            desync_reason: None,
        }
    }

    pub fn with_limits(mut self, max_frames: usize, max_bytes: usize) -> Self {
        self.max_frames = max_frames.max(1);
        self.max_bytes = max_bytes.max(1);
        self
    }

    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    pub fn experiment_id(&self) -> &str {
        &self.experiment_id
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn state(&self) -> UiState {
        self.state
    }

    pub fn bytes(&self) -> usize {
        self.bytes
    }

    pub fn len(&self) -> usize {
        self.frames.len()
    }

    pub fn is_empty(&self) -> bool {
        self.frames.is_empty()
    }

    pub fn last_seq(&self) -> u64 {
        self.last_seq
    }

    pub fn next_seq_hint(&self) -> u64 {
        self.last_seq.saturating_add(1)
    }

    pub fn begin_sync(&mut self) {
        if self.state != UiState::Closed {
            self.state = UiState::Syncing;
            self.desync_reason = None;
        }
    }

    /// Start a new target generation after an overflow, invalid delta or
    /// explicit reattachment. Old references never cross the generation.
    pub fn start_new_generation(&mut self, reason: &str) -> u64 {
        if self.state == UiState::Closed {
            return self.generation;
        }
        self.mark_active_stale(StaleReason::GenerationInvalidated);
        self.generation = self.generation.saturating_add(1);
        self.last_seq = 0;
        self.state = UiState::Syncing;
        self.desync_reason = None;
        let _ = reason;
        self.generation
    }

    /// Invalidate the current generation because frames were lost.
    pub fn invalidate(&mut self, reason: impl Into<String>) -> u64 {
        if self.state == UiState::Closed {
            return self.generation;
        }
        let reason = reason.into();
        self.mark_active_stale(StaleReason::GenerationInvalidated);
        self.generation = self.generation.saturating_add(1);
        self.last_seq = 0;
        self.state = UiState::Desynced;
        self.desync_reason = Some(reason);
        self.generation
    }

    /// Close the history permanently. All references become unreadable.
    pub fn close(&mut self) {
        self.mark_active_stale(StaleReason::Closed);
        self.state = UiState::Closed;
    }

    fn mark_active_stale(&mut self, reason: StaleReason) {
        let active = std::mem::take(&mut self.active);
        for (id, _) in active {
            self.insert_tombstone(id, reason);
        }
        self.frames.clear();
        self.bytes = 0;
    }

    fn insert_tombstone(&mut self, id: String, reason: StaleReason) {
        self.stale.insert(id.clone(), reason);
        self.stale_order.push_back(id);
        while self.stale_order.len() > MAX_TOMBSTONES {
            if let Some(old) = self.stale_order.pop_front() {
                self.stale.remove(&old);
            }
        }
    }

    fn make_frame_id(&self, generation: u64, seq: u64) -> String {
        Frame::make_id(&self.session_id, &self.experiment_id, generation, seq)
    }

    fn validate_frame_shape(&self, frame: &Frame) -> Result<(), HistoryError> {
        if frame.width == 0 || frame.height == 0 {
            return Err(HistoryError::InvalidParams(
                "frame dimensions must be positive".to_string(),
            ));
        }
        if usize::from(frame.width) > MAX_GRID_COLS || usize::from(frame.height) > MAX_GRID_ROWS {
            return Err(HistoryError::InvalidParams(format!(
                "frame size {}x{} exceeds {}x{}",
                frame.width, frame.height, MAX_GRID_COLS, MAX_GRID_ROWS
            )));
        }
        Ok(())
    }

    /// Publish an immutable complete frame. The store assigns or validates its
    /// sequence and frame reference, rejects out-of-order frames, and enforces
    /// the frame count and byte limits by evicting the oldest frames first.
    pub fn publish(&mut self, mut frame: Frame) -> Result<Arc<Frame>, HistoryError> {
        if self.state == UiState::Closed {
            return Err(HistoryError::Closed);
        }
        if self.state == UiState::Desynced {
            return Err(HistoryError::DesyncRequired(
                self.desync_reason
                    .clone()
                    .unwrap_or_else(|| "lost frames".to_string()),
            ));
        }
        self.validate_frame_shape(&frame)?;
        if frame.generation == 0 {
            frame.generation = self.generation;
        }
        if frame.generation != self.generation {
            return Err(HistoryError::StaleGeneration(frame.frame_id.clone()));
        }
        if frame.seq == 0 {
            frame.seq = self.last_seq.saturating_add(1);
        } else if frame.seq <= self.last_seq {
            return Err(HistoryError::OutOfOrder {
                seq: frame.seq,
                last: self.last_seq,
            });
        }
        let bytes = frame.approx_bytes();
        if bytes > self.max_bytes {
            self.invalidate(format!(
                "frame payload {bytes} bytes exceeds {} bytes",
                self.max_bytes
            ));
            return Err(HistoryError::FrameTooLarge {
                bytes,
                limit: self.max_bytes,
            });
        }
        frame.frame_id = self.make_frame_id(self.generation, frame.seq);
        self.last_seq = frame.seq;
        let frame = Arc::new(frame);
        self.active
            .insert(frame.frame_id.clone(), Arc::clone(&frame));
        self.frames.push_back(Arc::clone(&frame));
        self.bytes = self.bytes.saturating_add(bytes);
        while self.frames.len() > self.max_frames || self.bytes > self.max_bytes {
            let Some(old) = self.frames.pop_front() else {
                break;
            };
            // Never evict the frame that was just published in a single-frame
            // store; callers get to read the current frame they paid for.
            if old.frame_id == frame.frame_id && self.frames.is_empty() {
                self.frames.push_back(old);
                break;
            }
            let old_bytes = old.approx_bytes();
            self.bytes = self.bytes.saturating_sub(old_bytes);
            self.active.remove(&old.frame_id);
            self.insert_tombstone(old.frame_id.clone(), StaleReason::Evicted);
        }
        self.state = UiState::Readable;
        Ok(frame)
    }

    /// Retained frames of the requested generation with sequence greater than
    /// `after_seq`, in publication order. Used by waits so a middle frame that
    /// satisfied a condition is not skipped when refreshes arrive quickly.
    pub fn frames_after(&self, generation: u64, after_seq: u64) -> Vec<Arc<Frame>> {
        if generation != self.generation {
            return Vec::new();
        }
        self.frames
            .iter()
            .filter(|frame| frame.seq > after_seq)
            .cloned()
            .collect()
    }

    pub fn latest(&self) -> Result<Arc<Frame>, HistoryError> {
        match self.state {
            UiState::Closed => Err(HistoryError::Closed),
            UiState::Desynced => Err(HistoryError::DesyncRequired(
                self.desync_reason.clone().unwrap_or_default(),
            )),
            _ => self.frames.back().cloned().ok_or(HistoryError::NoFrame),
        }
    }

    /// Resolve a frame reference. Missing frames never fall back to newest.
    pub fn get(&self, frame_id: &str) -> Result<Arc<Frame>, HistoryError> {
        if let Some(frame) = self.active.get(frame_id) {
            return Ok(Arc::clone(frame));
        }
        if let Some(reason) = self.stale.get(frame_id) {
            return Err(reason.into_error(frame_id));
        }
        let session_prefix = format!("{}:", self.session_id);
        if !frame_id.starts_with(&session_prefix) {
            return Err(HistoryError::CrossSession(frame_id.to_string()));
        }
        let rest = &frame_id[session_prefix.len()..];
        let experiment_prefix = format!("{}:", self.experiment_id);
        if !rest.starts_with(&experiment_prefix) {
            return Err(HistoryError::CrossExperiment(frame_id.to_string()));
        }
        let suffix = &rest[experiment_prefix.len()..];
        if let Some(generation_and_seq) = suffix.strip_prefix('g')
            && let Some((generation_raw, seq_raw)) = generation_and_seq.split_once(":f")
            && let (Ok(generation), Ok(seq)) =
                (generation_raw.parse::<u64>(), seq_raw.parse::<u64>())
        {
            if generation < self.generation {
                return Err(HistoryError::StaleGeneration(frame_id.to_string()));
            }
            if generation == self.generation && seq > self.last_seq {
                return Err(HistoryError::FutureStep(frame_id.to_string()));
            }
        }
        Err(HistoryError::UnknownFrame(frame_id.to_string()))
    }

    /// Compare two frames. Text changes are reported separately from cursor or
    /// mode-only changes; missing rows on one side are `null`, while existing
    /// empty rows are empty strings.
    pub fn diff(&self, base: &str, target: Option<&str>) -> Result<ScreenDiff, HistoryError> {
        let base_frame = self.get(base)?;
        let target_frame = match target {
            Some(id) => self.get(id)?,
            None => self.latest()?,
        };
        Ok(ScreenDiff::between(&base_frame, &target_frame))
    }

    /// Page a frame's text into at most `max_bytes` of payload. The frame is
    /// resolved by exact reference, so concurrent refreshes never switch the
    /// pages to another frame.
    pub fn page(
        &self,
        frame_id: Option<&str>,
        cursor: usize,
        limit: Option<usize>,
        max_bytes: Option<usize>,
    ) -> Result<Value, HistoryError> {
        let frame = match frame_id {
            Some(id) => self.get(id)?,
            None => self.latest()?,
        };
        let budget = max_bytes
            .unwrap_or(MAX_TEXT_BYTES)
            .clamp(16, MAX_TEXT_BYTES);
        Ok(frame.page_json(cursor, limit, budget, limit))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LineChange {
    pub row: usize,
    /// `null` when the row does not exist in the base frame.
    pub before: Option<String>,
    /// `null` when the row does not exist in the target frame.
    pub after: Option<String>,
}

impl LineChange {
    pub fn to_json(&self) -> Value {
        json!({ "row": self.row, "before": self.before, "after": self.after })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScreenDiff {
    pub base_frame_id: String,
    pub target_frame_id: String,
    pub base_seq: u64,
    pub target_seq: u64,
    pub changes: Vec<LineChange>,
    pub text_changed: bool,
    pub before_size: (u16, u16),
    pub after_size: (u16, u16),
    pub before_cursor: (u16, u16),
    pub after_cursor: (u16, u16),
    pub before_mode: String,
    pub after_mode: String,
}

impl ScreenDiff {
    pub fn between(base: &Frame, target: &Frame) -> Self {
        let rows = usize::from(base.height.max(target.height));
        let mut changes = Vec::new();
        for row in 0..rows {
            let before = base.lines.get(row).cloned();
            let after = target.lines.get(row).cloned();
            if before != after {
                changes.push(LineChange { row, before, after });
            }
        }
        let text_changed = !changes.is_empty();
        Self {
            base_frame_id: base.frame_id.clone(),
            target_frame_id: target.frame_id.clone(),
            base_seq: base.seq,
            target_seq: target.seq,
            changes,
            text_changed,
            before_size: (base.width, base.height),
            after_size: (target.width, target.height),
            before_cursor: (base.cursor.row, base.cursor.col),
            after_cursor: (target.cursor.row, target.cursor.col),
            before_mode: base.mode.clone(),
            after_mode: target.mode.clone(),
        }
    }

    pub fn size_changed(&self) -> bool {
        self.before_size != self.after_size
    }

    pub fn cursor_changed(&self) -> bool {
        self.before_cursor != self.after_cursor
    }

    pub fn mode_changed(&self) -> bool {
        self.before_mode != self.after_mode
    }

    pub fn any_changed(&self) -> bool {
        self.text_changed || self.size_changed() || self.cursor_changed() || self.mode_changed()
    }

    pub fn to_json(&self) -> Value {
        json!({
            "base": self.base_frame_id,
            "target": self.target_frame_id,
            "base_frame_id": self.base_frame_id,
            "target_frame_id": self.target_frame_id,
            "source": "observed",
            "changed_lines": self.changes.iter().map(LineChange::to_json).collect::<Vec<_>>(),
            "lines": self.changes.iter().map(LineChange::to_json).collect::<Vec<_>>(),
            "changed": self.any_changed(),
            "text_changed": self.text_changed,
            "size": {
                "before": { "width": self.before_size.0, "height": self.before_size.1 },
                "after": { "width": self.after_size.0, "height": self.after_size.1 },
                "changed": self.size_changed(),
            },
            "cursor": {
                "before": { "row": self.before_cursor.0, "col": self.before_cursor.1 },
                "after": { "row": self.after_cursor.0, "col": self.after_cursor.1 },
                "changed": self.cursor_changed(),
            },
            "mode": {
                "before": self.before_mode,
                "after": self.after_mode,
                "changed": self.mode_changed(),
            },
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WaitCondition {
    TextPresent,
    TextAbsent,
    NextRefresh,
    Changed,
    Idle,
}

impl WaitCondition {
    pub fn as_str(self) -> &'static str {
        match self {
            WaitCondition::TextPresent => "text_present",
            WaitCondition::TextAbsent => "text_absent",
            WaitCondition::NextRefresh => "next_refresh",
            WaitCondition::Changed => "changed",
            WaitCondition::Idle => "idle",
        }
    }
}

pub fn parse_condition(raw: &str) -> Option<WaitCondition> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "text" | "text_present" | "text_appears" | "appears" | "appear" | "present" => {
            Some(WaitCondition::TextPresent)
        }
        "text_absent" | "text_disappears" | "disappears" | "disappear" | "absent"
        | "not_present" => Some(WaitCondition::TextAbsent),
        "next_refresh" | "refresh" | "next_flush" | "flush" => Some(WaitCondition::NextRefresh),
        "changed" | "change" | "screen_changed" | "changed_screen" => Some(WaitCondition::Changed),
        "idle" | "quiet" | "idle_screen" => Some(WaitCondition::Idle),
        _ => None,
    }
}

#[derive(Debug, Clone)]
pub enum WaitEvent {
    /// Condition is not satisfied yet; keep observing.
    Continue,
    Matched {
        frame: Arc<Frame>,
        elapsed_ms: u64,
    },
    Timeout {
        condition: WaitCondition,
        elapsed_ms: u64,
        last_frame: Option<Arc<Frame>>,
    },
    ResyncRequired {
        condition: WaitCondition,
        last_frame: Option<Arc<Frame>>,
        reason: String,
    },
    Cancelled {
        condition: WaitCondition,
        last_frame: Option<Arc<Frame>>,
    },
    /// The underlying observation source (terminal window or process) went
    /// away before the condition could be committed.
    SourceLost {
        condition: WaitCondition,
        last_frame: Option<Arc<Frame>>,
        reason: String,
    },
    Error(HistoryError),
}

impl WaitEvent {
    pub fn is_matched(&self) -> bool {
        matches!(self, WaitEvent::Matched { .. })
    }
}

type FrameMatcher = Arc<dyn Fn(&Frame) -> bool + Send + Sync>;

/// Pure condition wait model. Time is passed in explicitly so tests can drive
/// manual clocks; the async runtime feeds it published frames and ticks.
#[derive(Clone)]
pub struct WaitTracker {
    pub condition: WaitCondition,
    pub text: Option<String>,
    pub timeout_ms: u64,
    pub idle_ms: u64,
    pub started_ms: u64,
    pub initial_seq: u64,
    pub initial_generation: u64,
    baseline: Option<Arc<Frame>>,
    last_frame: Option<Arc<Frame>>,
    last_refresh_ms: u64,
    last_seen_seq: u64,
    frame_matcher: Option<FrameMatcher>,
}

impl std::fmt::Debug for WaitTracker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WaitTracker")
            .field("condition", &self.condition)
            .field("text", &self.text)
            .field("timeout_ms", &self.timeout_ms)
            .field("idle_ms", &self.idle_ms)
            .field("started_ms", &self.started_ms)
            .field("initial_seq", &self.initial_seq)
            .field("initial_generation", &self.initial_generation)
            .field("has_matcher", &self.frame_matcher.is_some())
            .finish()
    }
}

impl WaitTracker {
    pub fn new(
        condition: WaitCondition,
        text: Option<String>,
        timeout_ms: u64,
        idle_ms: u64,
        started_ms: u64,
        generation: u64,
    ) -> Result<Self, HistoryError> {
        if matches!(
            condition,
            WaitCondition::TextPresent | WaitCondition::TextAbsent
        ) && text.as_deref().is_none_or(str::is_empty)
        {
            return Err(HistoryError::EmptyText);
        }
        Ok(Self {
            condition,
            text,
            timeout_ms,
            idle_ms,
            started_ms,
            initial_seq: 0,
            initial_generation: generation,
            baseline: None,
            last_frame: None,
            last_refresh_ms: started_ms,
            last_seen_seq: 0,
            frame_matcher: None,
        })
    }

    /// Build a tracker whose text presence is decided by a frame predicate
    /// (for example a region-scoped literal or regex matcher).
    pub fn new_with_matcher(
        condition: WaitCondition,
        timeout_ms: u64,
        idle_ms: u64,
        started_ms: u64,
        generation: u64,
        predicate: Arc<dyn Fn(&Frame) -> bool + Send + Sync>,
    ) -> Self {
        Self {
            condition,
            text: None,
            timeout_ms,
            idle_ms,
            started_ms,
            initial_seq: 0,
            initial_generation: generation,
            baseline: None,
            last_frame: None,
            last_refresh_ms: started_ms,
            last_seen_seq: 0,
            frame_matcher: Some(predicate),
        }
    }

    /// Arm the tracker against the current frame (if any) and optional explicit
    /// `since` baseline. Returns an immediate match when the current frame
    /// already satisfies the condition (T026).
    pub fn arm(
        &mut self,
        current: Option<Arc<Frame>>,
        since: Option<Arc<Frame>>,
        now_ms: u64,
    ) -> Option<WaitEvent> {
        self.initial_seq = current.as_ref().map(|f| f.seq).unwrap_or(0);
        self.last_seen_seq = self.initial_seq;
        match self.condition {
            WaitCondition::TextPresent | WaitCondition::TextAbsent => {
                if let Some(frame) = current {
                    let matched = self.frame_matches(&frame);
                    self.last_frame = Some(Arc::clone(&frame));
                    if matched {
                        return Some(WaitEvent::Matched {
                            frame,
                            elapsed_ms: now_ms.saturating_sub(self.started_ms),
                        });
                    }
                }
            }
            WaitCondition::NextRefresh => {
                self.last_frame = current;
            }
            WaitCondition::Changed => {
                if let Some(since) = since {
                    self.baseline = Some(Arc::clone(&since));
                    if let Some(frame) = current {
                        self.last_frame = Some(Arc::clone(&frame));
                        if frame.seq > since.seq
                            && ScreenDiff::between(&since, &frame).any_changed()
                        {
                            return Some(WaitEvent::Matched {
                                frame,
                                elapsed_ms: now_ms.saturating_sub(self.started_ms),
                            });
                        }
                    }
                } else if let Some(frame) = current {
                    self.baseline = Some(Arc::clone(&frame));
                    self.last_frame = Some(frame);
                }
            }
            WaitCondition::Idle => {
                self.last_frame = current;
                self.last_refresh_ms = now_ms;
                if self.idle_ms == 0
                    && let Some(frame) = self.last_frame.clone()
                {
                    return Some(WaitEvent::Matched {
                        frame,
                        elapsed_ms: now_ms.saturating_sub(self.started_ms),
                    });
                }
            }
        }
        None
    }

    fn frame_matches(&self, frame: &Frame) -> bool {
        if let Some(predicate) = &self.frame_matcher {
            let present = predicate(frame);
            return match self.condition {
                WaitCondition::TextPresent => present,
                WaitCondition::TextAbsent => !present,
                _ => false,
            };
        }
        let needle = self.text.as_deref().unwrap_or("");
        match self.condition {
            WaitCondition::TextPresent => frame.contains_text(needle),
            WaitCondition::TextAbsent => !frame.contains_text(needle),
            WaitCondition::NextRefresh => frame.seq > self.initial_seq,
            WaitCondition::Changed => unreachable!("changed is checked in on_frame"),
            WaitCondition::Idle => unreachable!("idle is checked in on_tick"),
        }
    }

    /// Evaluate one newly published frame in order.
    pub fn on_frame(&mut self, frame: Arc<Frame>, now_ms: u64) -> WaitEvent {
        if frame.generation != self.initial_generation {
            return WaitEvent::ResyncRequired {
                condition: self.condition,
                last_frame: self.last_frame.clone(),
                reason: "target generation changed while waiting".to_string(),
            };
        }
        if frame.seq <= self.last_seen_seq && self.condition != WaitCondition::Changed {
            // Already checked the current frame at arm time.
            if self.condition == WaitCondition::TextPresent
                || self.condition == WaitCondition::TextAbsent
            {
                return self.check_timeout(now_ms);
            }
        }
        self.last_seen_seq = self.last_seen_seq.max(frame.seq);
        match self.condition {
            WaitCondition::TextPresent | WaitCondition::TextAbsent => {
                let matched = self.frame_matches(&frame);
                self.last_frame = Some(Arc::clone(&frame));
                if matched {
                    WaitEvent::Matched {
                        frame,
                        elapsed_ms: now_ms.saturating_sub(self.started_ms),
                    }
                } else {
                    self.check_timeout(now_ms)
                }
            }
            WaitCondition::NextRefresh => {
                self.last_frame = Some(Arc::clone(&frame));
                if frame.seq > self.initial_seq {
                    WaitEvent::Matched {
                        frame,
                        elapsed_ms: now_ms.saturating_sub(self.started_ms),
                    }
                } else {
                    self.check_timeout(now_ms)
                }
            }
            WaitCondition::Changed => {
                if self.baseline.is_none() {
                    self.baseline = Some(Arc::clone(&frame));
                    self.last_frame = Some(frame);
                    return self.check_timeout(now_ms);
                }
                let baseline = self.baseline.clone().expect("checked above");
                if frame.seq <= baseline.seq {
                    return self.check_timeout(now_ms);
                }
                let changed = ScreenDiff::between(&baseline, &frame).any_changed();
                self.last_frame = Some(Arc::clone(&frame));
                if changed {
                    WaitEvent::Matched {
                        frame,
                        elapsed_ms: now_ms.saturating_sub(self.started_ms),
                    }
                } else {
                    self.check_timeout(now_ms)
                }
            }
            WaitCondition::Idle => {
                self.last_refresh_ms = now_ms;
                self.last_frame = Some(frame);
                self.check_timeout(now_ms)
            }
        }
    }

    /// Advance time without a new frame. Handles timeout and idle completion.
    pub fn on_tick(&mut self, now_ms: u64) -> WaitEvent {
        if self.condition == WaitCondition::Idle
            && self.last_frame.is_some()
            && now_ms.saturating_sub(self.last_refresh_ms) >= self.idle_ms
        {
            return WaitEvent::Matched {
                frame: self.last_frame.clone().expect("checked above"),
                elapsed_ms: now_ms.saturating_sub(self.started_ms),
            };
        }
        self.check_timeout(now_ms)
    }

    fn check_timeout(&self, now_ms: u64) -> WaitEvent {
        let elapsed = now_ms.saturating_sub(self.started_ms);
        if elapsed >= self.timeout_ms {
            WaitEvent::Timeout {
                condition: self.condition,
                elapsed_ms: elapsed,
                last_frame: self.last_frame.clone(),
            }
        } else {
            WaitEvent::Continue
        }
    }

    pub fn last_frame(&self) -> Option<&Arc<Frame>> {
        self.last_frame.as_ref()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(seq: u64, lines: &[&str], width: u16, height: u16) -> Frame {
        let lines: Vec<String> = lines.iter().map(|line| line.to_string()).collect();
        let mut raw_lines = lines.clone();
        while raw_lines.len() < usize::from(height) {
            raw_lines.push(String::new());
        }
        Frame {
            frame_id: String::new(),
            seq,
            generation: 1,
            width,
            height,
            lines,
            raw_lines,
            cursor: Default::default(),
            mode: "normal".to_string(),
            cells: Vec::new(),
            source: "observed".to_string(),
            basis: "test".to_string(),
            cursor_available: true,
            columns_source: "grid".to_string(),
            colors: None,
        }
    }

    fn store_with(frames: Vec<Frame>) -> (FrameStore, Vec<String>) {
        let mut store = FrameStore::new("sess", "exp");
        let mut ids = Vec::new();
        for frame in frames {
            let published = store.publish(frame).unwrap();
            ids.push(published.frame_id.clone());
        }
        (store, ids)
    }

    #[test]
    fn t025_ae2_readers_share_refs_without_advancing_each_other_and_stale_refs_fail() {
        let (store, ids) = store_with(vec![
            frame(1, &["one"], 10, 2),
            frame(2, &["one", "two"], 12, 3),
            frame(3, &["one", "three"], 10, 2),
        ]);
        let first = store.diff(&ids[0], Some(&ids[1])).unwrap().to_json();
        let second = store.diff(&ids[0], Some(&ids[2])).unwrap().to_json();
        let repeated = store.diff(&ids[0], Some(&ids[1])).unwrap().to_json();
        assert_eq!(first, repeated);
        assert_ne!(first, second);
        assert!(first["size"]["changed"].as_bool().unwrap());
        assert!(matches!(
            store.get("sess:exp:g1:f99"),
            Err(HistoryError::FutureStep(_))
        ));
        assert!(matches!(
            store.diff("sess:exp:g1:f99", None),
            Err(HistoryError::FutureStep(_))
        ));
    }

    #[test]
    fn t026_target_text_before_wait_matches_immediately_and_absent_checks_current() {
        let present = Arc::new(frame(1, &["ready"], 10, 2));
        let mut tracker = WaitTracker::new(
            WaitCondition::TextPresent,
            Some("ready".into()),
            1000,
            0,
            0,
            1,
        )
        .unwrap();
        let event = tracker.arm(Some(present), None, 0).unwrap();
        assert!(matches!(event, WaitEvent::Matched { .. }));

        let absent = Arc::new(frame(2, &["ready"], 10, 2));
        let mut tracker = WaitTracker::new(
            WaitCondition::TextAbsent,
            Some("missing".into()),
            1000,
            0,
            0,
            1,
        )
        .unwrap();
        let event = tracker.arm(Some(absent), None, 0).unwrap();
        assert!(matches!(event, WaitEvent::Matched { .. }));

        let target = Arc::new(frame(3, &["ready"], 10, 2));
        let mut tracker = WaitTracker::new(
            WaitCondition::TextAbsent,
            Some("ready".into()),
            1000,
            0,
            0,
            1,
        )
        .unwrap();
        assert!(tracker.arm(Some(target), None, 0).is_none());
    }

    #[test]
    fn t027_waits_check_every_frame_and_return_middle_match_evidence() {
        let current = Arc::new(frame(1, &["idle"], 20, 2));
        let mut tracker = WaitTracker::new(
            WaitCondition::TextPresent,
            Some("hit".into()),
            1000,
            0,
            0,
            1,
        )
        .unwrap();
        assert!(tracker.arm(Some(current), None, 0).is_none());
        let middle = Arc::new(frame(2, &["hit"], 20, 2));
        let after = Arc::new(frame(3, &["idle"], 20, 2));
        let event = tracker.on_frame(middle, 10);
        match event {
            WaitEvent::Matched { frame, .. } => assert_eq!(frame.seq, 2),
            other => panic!("expected match, got {other:?}"),
        }
        let event = tracker.on_frame(after, 20);
        assert!(matches!(event, WaitEvent::Continue));
    }

    #[test]
    fn t028_next_refresh_allows_same_content_and_changed_waits_for_difference() {
        let content = Arc::new(frame(1, &["same"], 10, 2));
        let mut next = WaitTracker::new(WaitCondition::NextRefresh, None, 1000, 0, 0, 1).unwrap();
        assert!(next.arm(Some(content.clone()), None, 0).is_none());
        let same_new = Arc::new(frame(2, &["same"], 10, 2));
        assert!(matches!(
            next.on_frame(same_new.clone(), 5),
            WaitEvent::Matched { frame, .. } if frame.seq == 2
        ));

        let mut changed = WaitTracker::new(WaitCondition::Changed, None, 1000, 0, 0, 1).unwrap();
        assert!(changed.arm(Some(content), None, 0).is_none());
        assert!(matches!(changed.on_frame(same_new, 5), WaitEvent::Continue));
        let different = Arc::new(frame(3, &["different"], 10, 2));
        assert!(matches!(
            changed.on_frame(different, 10),
            WaitEvent::Matched { frame, .. } if frame.seq == 3
        ));
    }

    #[test]
    fn t029_idle_timer_resets_on_each_refresh_and_continuous_refresh_times_out() {
        let mut tracker = WaitTracker::new(WaitCondition::Idle, None, 100, 50, 0, 1).unwrap();
        let first = Arc::new(frame(1, &["a"], 10, 2));
        assert!(tracker.arm(Some(first), None, 0).is_none());
        let second = Arc::new(frame(2, &["b"], 10, 2));
        let event = tracker.on_frame(second, 40);
        assert!(matches!(event, WaitEvent::Continue));
        let event = tracker.on_tick(60);
        assert!(matches!(event, WaitEvent::Continue));
        let event = tracker.on_tick(89);
        assert!(matches!(event, WaitEvent::Continue));
        let third = Arc::new(frame(3, &["c"], 10, 2));
        let event = tracker.on_frame(third, 95);
        assert!(matches!(event, WaitEvent::Continue));
        let event = tracker.on_tick(100);
        assert!(matches!(event, WaitEvent::Timeout { .. }));
        let mut quiet = WaitTracker::new(WaitCondition::Idle, None, 1000, 50, 0, 1).unwrap();
        let one = Arc::new(frame(4, &["q"], 10, 2));
        quiet.arm(Some(one), None, 0);
        let event = quiet.on_tick(55);
        assert!(matches!(event, WaitEvent::Matched { .. }));
    }

    #[test]
    fn t030_cursor_or_mode_only_diff_has_empty_lines_and_changed_fields() {
        let base = Arc::new(frame(1, &["same"], 10, 2));
        let mut target = frame(2, &["same"], 10, 2);
        target.cursor = super::super::grid::Cursor { row: 3, col: 4 };
        target.mode = "insert".to_string();
        let diff = ScreenDiff::between(&base, &Arc::new(target));
        assert!(diff.changes.is_empty());
        assert!(!diff.text_changed);
        assert!(diff.cursor_changed());
        assert!(diff.mode_changed());
        let json = diff.to_json();
        assert_eq!(json["changed_lines"], json!([]));
        assert_eq!(json["cursor"]["changed"], json!(true));
        assert_eq!(json["mode"]["changed"], json!(true));
    }

    #[test]
    fn t031_grow_shrink_and_delete_rows_distinguish_missing_side_from_empty_rows() {
        let base = Arc::new(frame(1, &["abcd", "row2"], 4, 2));
        let target = Arc::new(frame(2, &["ab", "", "new"], 2, 3));
        let diff = ScreenDiff::between(&base, &target);
        let json = diff.to_json();
        let changes = json["changed_lines"].as_array().unwrap();
        let row0 = changes.iter().find(|c| c["row"] == json!(0)).unwrap();
        assert_eq!(row0["before"], json!("abcd"));
        assert_eq!(row0["after"], json!("ab"));
        let row1 = changes.iter().find(|c| c["row"] == json!(1)).unwrap();
        assert_eq!(row1["before"], json!("row2"));
        assert_eq!(row1["after"], json!(""));
        let row2 = changes.iter().find(|c| c["row"] == json!(2)).unwrap();
        assert_eq!(row2["before"], Value::Null);
        assert_eq!(row2["after"], json!("new"));
        let deleted = ScreenDiff::between(
            &Arc::new(frame(3, &["keep", "gone"], 4, 2)),
            &Arc::new(frame(4, &["keep"], 4, 1)),
        );
        let json = deleted.to_json();
        let row1 = json["changed_lines"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["row"] == json!(1))
            .unwrap();
        assert_eq!(row1["before"], json!("gone"));
        assert_eq!(row1["after"], Value::Null);
    }

    #[test]
    fn t032_evicted_cross_experiment_future_and_empty_text_errors_are_distinct() {
        let mut store = FrameStore::new("sess", "exp").with_limits(2, MAX_HISTORY_BYTES);
        let old = store.publish(frame(1, &["one"], 10, 2)).unwrap();
        let _ = store.publish(frame(2, &["two"], 10, 2)).unwrap();
        let _ = store.publish(frame(3, &["three"], 10, 2)).unwrap();
        let evicted = store.get(&old.frame_id).unwrap_err();
        assert_eq!(evicted.code(), "frame_evicted");
        let cross_exp = store.get("sess:other:g1:f1").unwrap_err();
        assert_eq!(cross_exp.code(), "cross_experiment_frame");
        let cross_session = store.get("other:exp:g1:f1").unwrap_err();
        assert_eq!(cross_session.code(), "cross_session_frame");
        let future = store.get("sess:exp:g1:f99").unwrap_err();
        assert_eq!(future.code(), "future_frame");
        let empty = WaitTracker::new(
            WaitCondition::TextPresent,
            Some(String::new()),
            100,
            0,
            0,
            1,
        )
        .unwrap_err();
        assert_eq!(empty.code(), "empty_text");
    }

    #[test]
    fn t033_applying_line_diff_reconstructs_target_frame() {
        let base = Arc::new(frame(1, &["alpha", "beta", "gamma"], 8, 3));
        let target = Arc::new(frame(2, &["alpha", "BETA", "gamma", "delta"], 8, 4));
        let diff = ScreenDiff::between(&base, &target);
        let mut rebuilt: Vec<Option<String>> = base.lines.iter().cloned().map(Some).collect();
        if diff.after_size.1 as usize > rebuilt.len() {
            rebuilt.resize(diff.after_size.1 as usize, None);
        }
        for change in &diff.changes {
            if change.row < rebuilt.len() {
                rebuilt[change.row] = change.after.clone();
            }
        }
        let reconstructed: Vec<String> = rebuilt
            .into_iter()
            .take(diff.after_size.1 as usize)
            .map(|line| line.unwrap_or_default())
            .collect();
        assert_eq!(reconstructed, target.lines);
    }

    #[test]
    fn t034_paging_stays_on_original_frame_and_eviction_invalidates_it() {
        let mut store = FrameStore::new("sess", "exp").with_limits(2, MAX_HISTORY_BYTES);
        let lines: Vec<String> = (0..8).map(|index| format!("line-{index} ")).collect();
        let line_refs: Vec<&str> = lines.iter().map(String::as_str).collect();
        let original = store.publish(frame(1, &line_refs, 40, 8)).unwrap();
        let original_id = original.frame_id.clone();
        let small_budget = 24usize;
        let page1 = store
            .page(Some(&original_id), 0, None, Some(small_budget))
            .unwrap();
        let second = store.publish(frame(2, &["newer"], 40, 8)).unwrap();
        let page2 = store
            .page(Some(&original_id), 1, None, Some(small_budget))
            .unwrap();
        assert_eq!(page1["frame_id"], json!(original_id));
        assert_eq!(page2["frame_id"], json!(original_id));
        assert_eq!(page2["lines"][0], json!("line-1 "));
        assert_eq!(page2["seq"], json!(1));
        let _ = store.publish(frame(3, &["newest"], 40, 8)).unwrap();
        let _ = second;
        let error = store
            .page(Some(&original_id), 0, None, Some(small_budget))
            .unwrap_err();
        assert_eq!(error.code(), "frame_evicted");
    }

    #[test]
    fn a2_static_frames_do_not_satisfy_changed_and_refresh_tracks_basis() {
        let mut store = FrameStore::new("sess", "exp");
        let f0 = store.publish(frame(0, &["static"], 8, 2)).unwrap();
        let f1 = store.publish(frame(0, &["other"], 8, 2)).unwrap();
        let f2 = store.publish(frame(0, &["static"], 8, 2)).unwrap();
        let mut changed =
            WaitTracker::new(WaitCondition::Changed, None, 1000, 0, 0, store.generation()).unwrap();
        assert!(changed.arm(Some(Arc::clone(&f0)), None, 0).is_none());
        assert!(matches!(
            changed.on_frame(Arc::clone(&f1), 10),
            WaitEvent::Matched { .. }
        ));
        // A -> B -> A must not count as changed against the original frame.
        let mut changed_again =
            WaitTracker::new(WaitCondition::Changed, None, 1000, 0, 0, store.generation()).unwrap();
        assert!(changed_again.arm(Some(Arc::clone(&f0)), None, 0).is_none());
        assert!(matches!(
            changed_again.on_frame(Arc::clone(&f2), 20),
            WaitEvent::Continue
        ));

        // PTY refresh semantics: a complete output chunk can publish a frame
        // with identical content and still satisfy next_refresh.
        let mut refresh = WaitTracker::new(
            WaitCondition::NextRefresh,
            None,
            1000,
            0,
            0,
            store.generation(),
        )
        .unwrap();
        assert!(refresh.arm(Some(Arc::clone(&f0)), None, 0).is_none());
        let duplicate = store.publish(frame(0, &["static"], 8, 2)).unwrap();
        assert!(matches!(
            refresh.on_frame(duplicate, 30),
            WaitEvent::Matched { .. }
        ));
    }

    #[test]
    fn a3_idle_requires_full_quiet_window_and_no_frame_cannot_vanish() {
        let base = Arc::new(frame(1, &["loading"], 10, 2));
        let mut idle = WaitTracker::new(WaitCondition::Idle, None, 1000, 200, 0, 1).unwrap();
        assert!(idle.arm(Some(Arc::clone(&base)), None, 0).is_none());
        let updated = Arc::new(frame(2, &["loaded"], 10, 2));
        assert!(matches!(idle.on_frame(updated, 100), WaitEvent::Continue));
        // Only 150 ms of quiet at t=250; the refresh at 100 reset the clock.
        assert!(matches!(idle.on_tick(250), WaitEvent::Continue));
        assert!(matches!(idle.on_tick(300), WaitEvent::Matched { .. }));

        // Continuous updates never reach a quiet window and time out.
        let mut busy = WaitTracker::new(WaitCondition::Idle, None, 300, 200, 0, 1).unwrap();
        assert!(busy.arm(Some(Arc::clone(&base)), None, 0).is_none());
        let mut now = 50;
        let mut outcome = WaitEvent::Continue;
        while now <= 400 {
            outcome = busy.on_frame(Arc::new(frame(now / 50 + 2, &["busy"], 10, 2)), now);
            if !matches!(outcome, WaitEvent::Continue) {
                break;
            }
            now += 50;
        }
        assert!(matches!(outcome, WaitEvent::Timeout { .. }));

        // Absent text with no complete frame never matches and times out.
        let mut absent = WaitTracker::new(
            WaitCondition::TextAbsent,
            Some("loading".to_string()),
            50,
            0,
            0,
            1,
        )
        .unwrap();
        assert!(absent.arm(None, None, 0).is_none());
        assert!(matches!(absent.on_tick(50), WaitEvent::Timeout { .. }));
    }

    #[test]
    fn a5_diffs_report_cursor_line_and_size_changes_separately() {
        let mut f0 = frame(1, &["中文ABC", "second"], 10, 2);
        let mut cursor_moved = f0.clone();
        cursor_moved.seq = 2;
        cursor_moved.frame_id = "sess:exp:g1:f2".to_string();
        cursor_moved.cursor = super::super::grid::Cursor { row: 0, col: 4 };
        let diff = ScreenDiff::between(&f0, &cursor_moved);
        assert!(!diff.text_changed);
        assert!(diff.changes.is_empty());
        assert!(diff.cursor_changed());
        assert!(diff.any_changed());

        let mut line_written = f0.clone();
        line_written.seq = 3;
        line_written.frame_id = "sess:exp:g1:f3".to_string();
        line_written.lines[1] = "changed".to_string();
        let diff = ScreenDiff::between(&f0, &line_written);
        assert!(diff.text_changed);
        assert_eq!(diff.changes.len(), 1);
        assert_eq!(diff.changes[0].row, 1);
        assert_eq!(diff.changes[0].before.as_deref(), Some("second"));
        assert_eq!(diff.changes[0].after.as_deref(), Some("changed"));

        let mut resized = cursor_moved.clone();
        resized.seq = 4;
        resized.width = 12;
        resized.height = 3;
        resized.frame_id = "sess:exp:g1:f4".to_string();
        let diff = ScreenDiff::between(&cursor_moved, &resized);
        assert!(diff.size_changed());
        assert_eq!(diff.before_size, (10, 2));
        assert_eq!(diff.after_size, (12, 3));
        f0.frame_id.clear();
    }

    #[test]
    fn a6_frame_limits_reject_evicted_unknown_cross_and_big_frames() {
        let mut store = FrameStore::new("sess", "exp");
        let mut first_id = String::new();
        for index in 0..33u64 {
            let published = store
                .publish(frame(index + 1, &[&format!("frame-{index}")], 12, 2))
                .unwrap();
            if index == 0 {
                first_id = published.frame_id.clone();
            }
        }
        assert_eq!(store.len(), 32);
        assert_eq!(store.get(&first_id).unwrap_err().code(), "frame_evicted");
        assert_eq!(
            store.get("other:exp:g1:f1").unwrap_err().code(),
            "cross_session_frame"
        );
        assert_eq!(
            store.get("sess:other:g1:f1").unwrap_err().code(),
            "cross_experiment_frame"
        );
        assert_eq!(
            store.get("sess:exp:g0:f1").unwrap_err().code(),
            "stale_generation"
        );
        let store_generation = store.generation();

        let mut tight = FrameStore::new("sess", "exp").with_limits(32, 1024);
        let mut small = frame(1, &["small"], 10, 2);
        small.seq = 1;
        let kept = tight.publish(small).unwrap();
        let old_ref = kept.frame_id.clone();
        let mut huge = frame(2, &["huge"], 10, 2);
        huge.seq = 2;
        huge.lines = vec!["x".repeat(4096)];
        let error = tight.publish(huge).unwrap_err();
        assert_eq!(error.code(), "frame_too_large");
        assert_eq!(tight.generation(), 2);
        assert_eq!(tight.get(&old_ref).unwrap_err().code(), "stale_generation");
        assert!(tight.get("sess:exp:g1:f99").unwrap_err().code() == "stale_generation");
        // Rebuild after invalidation uses the fresh generation only.
        tight.begin_sync();
        let mut recovered = frame(2, &["recovered"], 10, 2);
        recovered.seq = 1;
        recovered.generation = 2;
        let recovered = tight.publish(recovered).unwrap();
        assert_eq!(recovered.generation, store_generation + 1);
        let page_a = tight
            .page(Some(&recovered.frame_id), 0, Some(1), None)
            .unwrap();
        let page_b = tight
            .page(Some(&recovered.frame_id), 0, Some(1), None)
            .unwrap();
        assert_eq!(page_a, page_b);
    }

    #[test]
    fn u4_history_budget_includes_colors_and_keeps_color_only_frames() {
        use std::collections::BTreeMap;

        use crate::neovim::ui::grid::{DefaultColors, FrameColors, HighlightAttr};

        let mut attributes = BTreeMap::new();
        for id in 1..=40u64 {
            attributes.insert(
                id,
                HighlightAttr {
                    foreground: Some(0xff0000 + id as u32),
                    url: Some("x".repeat(64)),
                    ..Default::default()
                },
            );
        }
        let colors = FrameColors {
            default_colors: Some(DefaultColors {
                foreground: Some(0xffffff),
                background: Some(0x000000),
                ..Default::default()
            }),
            attributes,
            group_to_attr: BTreeMap::new(),
            complete: true,
            missing_ids: Vec::new(),
            reason: None,
            warnings: Vec::new(),
        };
        let mut colored = frame(1, &["same"], 8, 2);
        colored.colors = Some(colors.clone());
        let mut recolored = frame(2, &["same"], 8, 2);
        let mut changed_colors = colors.clone();
        changed_colors.attributes.get_mut(&1).unwrap().foreground = Some(0x00ff00);
        recolored.colors = Some(changed_colors);
        assert!(
            !colored.content_eq(&recolored),
            "color-only changes must not compare as identical frames"
        );
        let plain = frame(1, &["same"], 8, 2);
        assert!(
            colored.approx_bytes() >= plain.approx_bytes() + colors.approx_bytes(),
            "frame byte accounting must include color data"
        );

        let budget = colored.approx_bytes() + 64;
        let mut store = FrameStore::new("sess", "exp").with_limits(8, budget);
        let first = store.publish(colored).unwrap();
        let second = store.publish(recolored).unwrap();
        assert_ne!(first.frame_id, second.frame_id);
        assert!(
            store.bytes() <= budget,
            "history bytes {} exceed budget {}",
            store.bytes(),
            budget
        );
        assert!(matches!(
            store.get(&first.frame_id),
            Err(HistoryError::Evicted(_))
        ));
        assert!(store.get(&second.frame_id).is_ok());
    }
}
