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
            .clamp(256, MAX_TEXT_BYTES);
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
    Error(HistoryError),
}

impl WaitEvent {
    pub fn is_matched(&self) -> bool {
        matches!(self, WaitEvent::Matched { .. })
    }
}

/// Pure condition wait model. Time is passed in explicitly so tests can drive
/// manual clocks; the async runtime feeds it published frames and ticks.
#[derive(Debug, Clone)]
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
        })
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
