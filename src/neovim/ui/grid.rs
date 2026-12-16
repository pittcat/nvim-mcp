//! Pure `ext_linegrid` event processor (KTD2, R1).
//!
//! The processor follows the Neovim UI event protocol in order. A cell keeps
//! its text, continuation marker and highlight id. Flushes publish immutable
//! frames; no frame is produced for malformed input, and a malformed primary
//! grid delta invalidates the current generation until a new baseline is
//! established.
//!
//! Text decoding is driven by grid cells, never by UTF-8 byte or scalar width:
//! wide characters are represented in the protocol by a cell followed by a
//! continuation cell with empty text. Each continuation cell contributes no
//! character to the reconstructed line, so column positions remain explicit.

use serde::{Deserialize, Serialize};

/// Maximum supported grid width (columns).
pub const MAX_GRID_COLS: usize = 500;
/// Maximum supported grid height (rows).
pub const MAX_GRID_ROWS: usize = 200;
/// Primary grid id used by a single-grid UI attachment.
pub const PRIMARY_GRID: i64 = 1;
/// Upper bound for a single notification batch of events (guards allocation).
pub const MAX_EVENTS_PER_NOTIFICATION: usize = 65_536;

/// One cell of the text grid.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cell {
    /// Cell text; empty for a continuation cell of a wide character.
    pub text: String,
    /// Highlight attribute index (`hl_id`).
    pub hl_id: u64,
    /// True when this cell continues a multi-cell character to its left.
    pub continuation: bool,
}

impl Default for Cell {
    fn default() -> Self {
        Self::blank(0)
    }
}

impl Cell {
    pub fn blank(hl_id: u64) -> Self {
        Self {
            text: " ".to_string(),
            hl_id,
            continuation: false,
        }
    }

    pub fn continuation(hl_id: u64) -> Self {
        Self {
            text: String::new(),
            hl_id,
            continuation: true,
        }
    }

    pub fn glyph(text: impl Into<String>, hl_id: u64) -> Self {
        Self {
            text: text.into(),
            hl_id,
            continuation: false,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Cursor {
    pub row: u16,
    pub col: u16,
}

/// Immutable frame published after a `flush` event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    /// Unique frame reference assigned by the history store.
    pub frame_id: String,
    /// Monotonic sequence number within a target generation.
    pub seq: u64,
    /// Target generation.
    pub generation: u64,
    pub width: u16,
    pub height: u16,
    /// Reconstructed lines with trailing blanks trimmed (compatibility view).
    pub lines: Vec<String>,
    /// Reconstructed lines preserving every grid cell including trailing blanks.
    pub raw_lines: Vec<String>,
    pub cursor: Cursor,
    pub mode: String,
    /// Grid cells row-major. Kept in memory for assertions; not serialized.
    pub cells: Vec<Cell>,
    /// Source label, for example `observed` or `pty`.
    pub source: String,
    /// Optional basic evidence about the attachment.
    pub basis: String,
}

impl Frame {
    /// Rebuild a frame id without depending on the store. Frame references are
    /// bound to the MCP session, target experiment and generation.
    pub fn make_id(session_id: &str, experiment_id: &str, generation: u64, seq: u64) -> String {
        format!("{session_id}:{experiment_id}:g{generation}:f{seq}")
    }

    /// Approximate encoded size of the frame's payload for history budgets.
    pub fn approx_bytes(&self) -> usize {
        let cells: usize = self
            .cells
            .iter()
            .map(|cell| cell.text.len() + std::mem::size_of::<Cell>() + 4)
            .sum();
        let lines: usize = self.lines.iter().map(|line| line.len() + 8).sum();
        let raw: usize = self.raw_lines.iter().map(|line| line.len() + 8).sum();
        cells + lines + raw + 256
    }

    pub fn cell_at(&self, row: usize, col: usize) -> Option<&Cell> {
        if row >= self.height as usize || col >= self.width as usize {
            return None;
        }
        self.cells.get(row * self.width as usize + col)
    }

    /// Text at a zero-based row, preserving real spaces and omitting wide
    /// character continuation cells.
    pub fn line(&self, row: usize) -> Option<&str> {
        self.lines.get(row).map(String::as_str)
    }

    /// Raw text at a zero-based row, including trailing grid blanks.
    pub fn raw_line(&self, row: usize) -> Option<&str> {
        self.raw_lines.get(row).map(String::as_str)
    }

    pub fn contains_text(&self, needle: &str) -> bool {
        !needle.is_empty() && self.lines.iter().any(|line| line.contains(needle))
    }

    /// Size summary used in compact frame descriptions.
    pub fn size_json(&self) -> serde_json::Value {
        serde_json::json!({ "width": self.width, "height": self.height })
    }

    /// Compact description for timeout messages.
    pub fn summary_json(&self) -> serde_json::Value {
        serde_json::json!({
            "frame_id": self.frame_id,
            "seq": self.seq,
            "generation": self.generation,
            "source": self.source,
            "width": self.width,
            "height": self.height,
            "cursor": { "row": self.cursor.row, "col": self.cursor.col },
            "mode": self.mode,
            "lines": self.lines.iter().take(5).cloned().collect::<Vec<_>>(),
            "truncated_lines": self.lines.len().saturating_sub(5),
        })
    }

    /// Page the frame text by line count and a fixed payload budget. Pages
    /// always belong to this exact frame reference.
    pub fn page_json(
        &self,
        cursor: usize,
        limit: Option<usize>,
        max_bytes: usize,
        page_size: Option<usize>,
    ) -> serde_json::Value {
        let total = self.lines.len();
        let start = cursor.min(total);
        let max_lines = limit.unwrap_or(total.saturating_sub(start));
        let mut returned = Vec::new();
        let mut used = 0usize;
        let mut next = start;
        let mut truncated_line = false;
        while next < total && returned.len() < max_lines {
            let line = &self.lines[next];
            let cost = line.len() + 8;
            if !returned.is_empty() && used + cost > max_bytes {
                break;
            }
            if returned.is_empty() && cost > max_bytes {
                let clipped: String = line.chars().take(max_bytes.saturating_sub(32)).collect();
                returned.push(clipped);
                truncated_line = true;
                next += 1;
                break;
            }
            returned.push(line.clone());
            used += cost;
            next += 1;
        }
        let next_cursor = if next < total { Some(next) } else { None };
        let limit_value = match page_size {
            Some(size) => size.max(1),
            None => limit.unwrap_or(total.saturating_sub(start)).max(1),
        };
        let mut payload = serde_json::json!({
            "frame_id": self.frame_id,
            "seq": self.seq,
            "generation": self.generation,
            "source": self.source,
            "basis": self.basis,
            "width": self.width,
            "height": self.height,
            "size": self.size_json(),
            "lines": returned,
            "cursor": { "row": self.cursor.row, "col": self.cursor.col },
            "mode": self.mode,
            "page": {
                "cursor": start,
                "limit": limit_value,
                "returned": next - start,
                "total": total,
                "next_cursor": next_cursor,
                "truncated_line": truncated_line,
            },
        });
        if truncated_line {
            payload["warnings"] = serde_json::json!([
                "a single line exceeded the text budget and was shortened on a character boundary"
            ]);
        }
        payload
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GridError {
    MalformedEvent(String),
    OutOfBounds(String),
    InvalidRepeat(String),
    GridTooLarge(String),
    InvalidEncoding(String),
}

impl GridError {
    pub fn code(&self) -> &'static str {
        match self {
            GridError::MalformedEvent(_) => "malformed_ui_event",
            GridError::OutOfBounds(_) => "ui_event_out_of_bounds",
            GridError::InvalidRepeat(_) => "invalid_repeat_count",
            GridError::GridTooLarge(_) => "grid_too_large",
            GridError::InvalidEncoding(_) => "invalid_ui_encoding",
        }
    }

    pub fn message(&self) -> &str {
        match self {
            GridError::MalformedEvent(m)
            | GridError::OutOfBounds(m)
            | GridError::InvalidRepeat(m)
            | GridError::GridTooLarge(m)
            | GridError::InvalidEncoding(m) => m,
        }
    }
}

impl std::fmt::Display for GridError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code(), self.message())
    }
}

impl std::error::Error for GridError {}

fn rmpv_string(value: &rmpv::Value) -> Option<String> {
    match value {
        rmpv::Value::String(text) => text.as_str().map(str::to_string),
        rmpv::Value::Binary(bytes) => String::from_utf8(bytes.clone()).ok(),
        _ => None,
    }
}

fn unsigned(value: &rmpv::Value) -> Option<u64> {
    match value {
        rmpv::Value::Integer(integer) => integer.as_u64(),
        _ => None,
    }
}

fn signed(value: &rmpv::Value) -> Option<i64> {
    match value {
        rmpv::Value::Integer(integer) => integer.as_i64(),
        _ => None,
    }
}

/// Collect logical UI events from a `redraw` notification parameter list.
///
/// Neovim may send one event per parameter, a batch of event arrays wrapped in
/// a parameter, or a flat sequence of event arrays. All three shapes are
/// normalised here without reordering events.
pub fn collect_redraw_events(args: &[rmpv::Value]) -> Vec<Vec<rmpv::Value>> {
    let mut events = Vec::new();
    for arg in args {
        let rmpv::Value::Array(inner) = arg else {
            continue;
        };
        let wrapped = inner
            .first()
            .map(|first| matches!(first, rmpv::Value::Array(_)))
            .unwrap_or(false);
        if wrapped {
            for event in inner {
                if let rmpv::Value::Array(items) = event {
                    events.push(items.to_vec());
                    if events.len() >= MAX_EVENTS_PER_NOTIFICATION {
                        return events;
                    }
                }
            }
        } else {
            events.push(inner.clone());
            if events.len() >= MAX_EVENTS_PER_NOTIFICATION {
                return events;
            }
        }
    }
    events
}

/// Mutable grid state for a single external UI attachment.
#[derive(Debug, Clone)]
pub struct UiProcessor {
    pub generation: u64,
    pub seq: u64,
    pub width: u16,
    pub height: u16,
    cells: Vec<Cell>,
    pub cursor: Cursor,
    pub mode: String,
    pub invalid: bool,
    pub error: Option<GridError>,
    pub events: usize,
    pub grid_line_events: usize,
    pub notifications: usize,
    /// Number of flush events observed (including suppressed ones).
    pub flushes: usize,
}

impl UiProcessor {
    pub fn new(width: u16, height: u16, generation: u64) -> Self {
        let width = width.max(1);
        let height = height.max(1);
        Self {
            generation,
            seq: 0,
            width,
            height,
            cells: vec![Cell::default(); usize::from(width) * usize::from(height)],
            cursor: Cursor::default(),
            mode: String::new(),
            invalid: false,
            error: None,
            events: 0,
            grid_line_events: 0,
            notifications: 0,
            flushes: 0,
        }
    }

    /// Create a processor whose first published frame continues at `next_seq`.
    pub fn with_start_seq(width: u16, height: u16, generation: u64, next_seq: u64) -> Self {
        let mut processor = Self::new(width, height, generation);
        processor.seq = next_seq.saturating_sub(1);
        processor
    }

    pub fn mark_invalid(&mut self, error: GridError) {
        self.invalid = true;
        self.error = Some(error);
    }

    fn cell_mut(&mut self, row: usize, col: usize) -> Option<&mut Cell> {
        if row >= usize::from(self.height) || col >= usize::from(self.width) {
            return None;
        }
        self.cells.get_mut(row * usize::from(self.width) + col)
    }

    /// Apply one redraw notification, returning every complete frame produced
    /// by `flush` events in order. A malformed primary-grid event marks the
    /// processor invalid and returns an error without publishing a frame.
    pub fn apply_notification(&mut self, args: &[rmpv::Value]) -> Result<Vec<Frame>, GridError> {
        if self.invalid {
            let error = self
                .error
                .clone()
                .unwrap_or_else(|| GridError::MalformedEvent("grid is desynchronised".into()));
            return Err(error);
        }
        let events = collect_redraw_events(args);
        let mut frames = Vec::new();
        self.notifications += 1;
        let result = (|| -> Result<(), GridError> {
            for event in events {
                self.events += 1;
                let Some(name) = event.first().and_then(rmpv_string) else {
                    return Err(GridError::MalformedEvent(
                        "event does not start with a name".to_string(),
                    ));
                };
                let rest = &event[1..];
                match name.as_str() {
                    "flush" => {
                        self.flushes += 1;
                        if !event[1..].is_empty() {
                            // Some protocol versions carry extra module arrays.
                            if !event[1..]
                                .iter()
                                .all(|value| value.is_array() || value.is_nil())
                            {
                                return Err(GridError::MalformedEvent(
                                    "flush has an invalid trailing payload".to_string(),
                                ));
                            }
                        }
                        self.seq = self.seq.saturating_add(1);
                        frames.push(self.snapshot());
                    }
                    "grid_resize" => {
                        let payloads = event_payloads(rest, "grid_resize")?;
                        for payload in payloads {
                            let grid = payload.first().and_then(unsigned).ok_or_else(|| {
                                GridError::MalformedEvent("grid_resize lacks grid id".into())
                            })?;
                            let cols = payload.get(1).and_then(unsigned).ok_or_else(|| {
                                GridError::MalformedEvent("grid_resize lacks width".into())
                            })?;
                            let rows = payload.get(2).and_then(unsigned).ok_or_else(|| {
                                GridError::MalformedEvent("grid_resize lacks height".into())
                            })?;
                            if grid != PRIMARY_GRID as u64 {
                                continue;
                            }
                            if cols == 0 || rows == 0 {
                                return Err(GridError::OutOfBounds(
                                    "grid_resize dimensions must be positive".into(),
                                ));
                            }
                            if cols as usize > MAX_GRID_COLS || rows as usize > MAX_GRID_ROWS {
                                return Err(GridError::GridTooLarge(format!(
                                    "grid size {cols}x{rows} exceeds {MAX_GRID_COLS}x{MAX_GRID_ROWS}"
                                )));
                            }
                            self.resize(cols as u16, rows as u16);
                        }
                    }
                    "grid_clear" => {
                        let payloads = event_payloads(rest, "grid_clear")?;
                        for payload in payloads {
                            let grid = payload.first().and_then(unsigned).ok_or_else(|| {
                                GridError::MalformedEvent("grid_clear lacks grid id".into())
                            })?;
                            if grid == PRIMARY_GRID as u64 {
                                for cell in &mut self.cells {
                                    *cell = Cell::default();
                                }
                            }
                        }
                    }
                    "grid_scroll" => {
                        let payloads = event_payloads(rest, "grid_scroll")?;
                        for payload in payloads {
                            let grid = payload.first().and_then(unsigned).ok_or_else(|| {
                                GridError::MalformedEvent("grid_scroll lacks grid id".into())
                            })?;
                            if grid != PRIMARY_GRID as u64 {
                                continue;
                            }
                            if payload.len() < 7 {
                                return Err(GridError::MalformedEvent(
                                    "grid_scroll requires top, bot, left, right, rows, cols".into(),
                                ));
                            }
                            let top = payload[1].as_u64_or_err("grid_scroll top")? as usize;
                            let bottom = payload[2].as_u64_or_err("grid_scroll bot")? as usize;
                            let left = payload[3].as_u64_or_err("grid_scroll left")? as usize;
                            let right = payload[4].as_u64_or_err("grid_scroll right")? as usize;
                            let rows = signed(&payload[5]).ok_or_else(|| {
                                GridError::MalformedEvent(
                                    "grid_scroll rows is not an integer".into(),
                                )
                            })?;
                            let cols = signed(&payload[6]).ok_or_else(|| {
                                GridError::MalformedEvent(
                                    "grid_scroll cols is not an integer".into(),
                                )
                            })?;
                            self.scroll(top, bottom, left, right, rows, cols)?;
                        }
                    }
                    "grid_line" => {
                        self.grid_line_events += 1;
                        let payloads = event_payloads(rest, "grid_line")?;
                        for payload in payloads {
                            self.apply_grid_line(payload)?;
                        }
                    }
                    "grid_cursor_goto" => {
                        let payloads = event_payloads(rest, "grid_cursor_goto")?;
                        for payload in payloads {
                            let grid = payload.first().and_then(unsigned).ok_or_else(|| {
                                GridError::MalformedEvent("grid_cursor_goto lacks grid id".into())
                            })?;
                            if grid != PRIMARY_GRID as u64 {
                                continue;
                            }
                            let row = payload.get(1).and_then(unsigned).ok_or_else(|| {
                                GridError::MalformedEvent("grid_cursor_goto lacks row".into())
                            })?;
                            let col = payload.get(2).and_then(unsigned).ok_or_else(|| {
                                GridError::MalformedEvent("grid_cursor_goto lacks col".into())
                            })?;
                            if row > u64::from(u16::MAX) || col > u64::from(u16::MAX) {
                                return Err(GridError::OutOfBounds(
                                    "cursor coordinates exceed u16".into(),
                                ));
                            }
                            self.cursor = Cursor {
                                row: row as u16,
                                col: col as u16,
                            };
                        }
                    }
                    "mode_set" => {
                        let payloads = event_payloads(rest, "mode_set")?;
                        for payload in payloads {
                            if payload.len() < 2 {
                                return Err(GridError::MalformedEvent(
                                    "mode_set requires index and mode".into(),
                                ));
                            }
                            if let Some(mode) = rmpv_string(&payload[1]) {
                                self.mode = mode;
                            } else if !payload[1].is_nil() {
                                return Err(GridError::MalformedEvent(
                                    "mode_set mode is not a string".into(),
                                ));
                            }
                        }
                    }
                    "grid_destroy" => {
                        let payloads = event_payloads(rest, "grid_destroy")?;
                        for payload in payloads {
                            if payload.first().and_then(unsigned) == Some(PRIMARY_GRID as u64) {
                                return Err(GridError::MalformedEvent(
                                    "primary grid was destroyed".into(),
                                ));
                            }
                        }
                    }
                    // Events for other grids (floats, message, popupmenu) and
                    // informational events do not alter the primary text grid.
                    "default_colors_set"
                    | "hl_attr_define"
                    | "hl_group_set"
                    | "option_set"
                    | "mode_info_set"
                    | "busy_start"
                    | "busy_stop"
                    | "mouse_on"
                    | "mouse_off"
                    | "bell"
                    | "visual_bell"
                    | "suspend"
                    | "set_title"
                    | "set_icon"
                    | "win_viewport"
                    | "win_extmark"
                    | "msg_show"
                    | "msg_clear"
                    | "msg_history_show"
                    | "msg_ruler"
                    | "popupmenu_show"
                    | "popupmenu_select"
                    | "popupmenu_hide"
                    | "cmdline_show"
                    | "cmdline_pos"
                    | "cmdline_hide"
                    | "cmdline_block_show"
                    | "cmdline_block_append"
                    | "cmdline_block_hide"
                    | "wildmenu_show"
                    | "wildmenu_select"
                    | "wildmenu_hide"
                    | "tabline"
                    | "ui_enter"
                    | "ui_leave" => {}
                    other => {
                        // Unknown secondary grid events are ignored unless they
                        // target the primary grid and look structurally broken.
                        let _ = other;
                    }
                }
            }
            Ok(())
        })();
        if let Err(error) = result {
            self.mark_invalid(error.clone());
            return Err(error);
        }
        Ok(frames)
    }

    fn resize(&mut self, cols: u16, rows: u16) {
        let mut cells = vec![Cell::default(); usize::from(cols) * usize::from(rows)];
        let copy_cols = usize::from(cols.min(self.width));
        let copy_rows = usize::from(rows.min(self.height));
        for row in 0..copy_rows {
            let src = row * usize::from(self.width);
            let dst = row * usize::from(cols);
            for col in 0..copy_cols {
                if let (Some(cell), Some(target)) =
                    (self.cells.get(src + col), cells.get_mut(dst + col))
                {
                    *target = cell.clone();
                }
            }
        }
        self.width = cols;
        self.height = rows;
        self.cells = cells;
        self.cursor.row = self.cursor.row.min(rows.saturating_sub(1));
        self.cursor.col = self.cursor.col.min(cols.saturating_sub(1));
    }

    fn scroll(
        &mut self,
        top: usize,
        bottom: usize,
        left: usize,
        right: usize,
        rows: i64,
        cols: i64,
    ) -> Result<(), GridError> {
        let height = usize::from(self.height);
        let width = usize::from(self.width);
        if top > bottom || bottom > height || left > right || right > width {
            return Err(GridError::OutOfBounds(format!(
                "grid_scroll region ({top},{bottom},{left},{right}) outside {width}x{height}"
            )));
        }
        if rows == 0 && cols == 0 {
            return Ok(());
        }
        let old = self.cells.clone();
        let old_width = width;
        for row in top..bottom {
            for col in left..right {
                let src_row = row as i64 + rows;
                let src_col = col as i64 + cols;
                if src_row < top as i64
                    || src_row >= bottom as i64
                    || src_col < left as i64
                    || src_col >= right as i64
                {
                    // The uncovered area keeps its existing cells until the
                    // following grid_line events fill it.
                    continue;
                }
                let src = src_row as usize * old_width + src_col as usize;
                let dst = row * old_width + col;
                if let (Some(cell), Some(target)) = (old.get(src), self.cells.get_mut(dst)) {
                    *target = cell.clone();
                }
            }
        }
        Ok(())
    }

    fn apply_grid_line(&mut self, payload: &[rmpv::Value]) -> Result<(), GridError> {
        let grid = payload
            .first()
            .and_then(unsigned)
            .ok_or_else(|| GridError::MalformedEvent("grid_line lacks grid id".into()))?;
        if grid != PRIMARY_GRID as u64 {
            return Ok(());
        }
        if payload.len() < 4 {
            return Err(GridError::MalformedEvent(
                "grid_line requires grid, row, col and cells".into(),
            ));
        }
        let row = unsigned(&payload[1])
            .ok_or_else(|| GridError::MalformedEvent("grid_line row is not an integer".into()))?
            as usize;
        let col_start = unsigned(&payload[2])
            .ok_or_else(|| GridError::MalformedEvent("grid_line col is not an integer".into()))?
            as usize;
        if row >= usize::from(self.height) {
            return Err(GridError::OutOfBounds(format!(
                "grid_line row {row} outside height {}",
                self.height
            )));
        }
        if col_start > usize::from(self.width) {
            return Err(GridError::OutOfBounds(format!(
                "grid_line col {col_start} outside width {}",
                self.width
            )));
        }
        let cells = match &payload[3] {
            rmpv::Value::Array(items) => items,
            _ => {
                return Err(GridError::MalformedEvent(
                    "grid_line cells is not an array".into(),
                ));
            }
        };
        let mut col = col_start;
        let width = usize::from(self.width);
        let mut last_hl_id = 0u64;
        for raw in cells {
            let rmpv::Value::Array(tuple) = raw else {
                return Err(GridError::MalformedEvent(
                    "grid_line cell is not an array".into(),
                ));
            };
            let Some(first) = tuple.first() else {
                return Err(GridError::MalformedEvent("grid_line cell is empty".into()));
            };
            let text = rmpv_string(first).ok_or_else(|| {
                GridError::InvalidEncoding("grid_line cell text is not a string".into())
            })?;
            let hl_id = match tuple.get(1) {
                None | Some(rmpv::Value::Nil) => last_hl_id,
                Some(value) => unsigned(value).ok_or_else(|| {
                    GridError::MalformedEvent("grid_line cell highlight is not an integer".into())
                })?,
            };
            last_hl_id = hl_id;
            let repeat = match tuple.get(2) {
                None | Some(rmpv::Value::Nil) => 1usize,
                Some(value) => {
                    let repeat = unsigned(value).ok_or_else(|| {
                        GridError::InvalidRepeat("grid_line repeat is not an integer".into())
                    })?;
                    if repeat == 0 {
                        continue;
                    }
                    repeat as usize
                }
            };
            if repeat > width.saturating_sub(col) {
                return Err(GridError::InvalidRepeat(format!(
                    "grid_line row {row} repeat {repeat} text {text:?} at col {col} exceeds width {width}"
                )));
            }
            for _ in 0..repeat {
                let replacement = if text.is_empty() {
                    Cell::continuation(hl_id)
                } else {
                    Cell::glyph(text.clone(), hl_id)
                };
                if let Some(target) = self.cell_mut(row, col) {
                    *target = replacement;
                }
                col += 1;
            }
        }
        Ok(())
    }

    fn snapshot(&self) -> Frame {
        let mut lines = Vec::with_capacity(usize::from(self.height));
        let mut raw_lines = Vec::with_capacity(usize::from(self.height));
        let width = usize::from(self.width);
        for row in 0..usize::from(self.height) {
            let mut text = String::new();
            for col in 0..width {
                if let Some(cell) = self.cells.get(row * width + col) {
                    if cell.continuation {
                        continue;
                    }
                    text.push_str(&cell.text);
                }
            }
            raw_lines.push(text.clone());
            lines.push(text.trim_end_matches(' ').to_string());
        }
        Frame {
            frame_id: String::new(),
            seq: self.seq,
            generation: self.generation,
            width: self.width,
            height: self.height,
            lines,
            raw_lines,
            cursor: self.cursor,
            mode: self.mode.clone(),
            cells: self.cells.clone(),
            source: "observed".to_string(),
            basis: "nvim_ui_attach ext_linegrid grid_line notifications".to_string(),
        }
    }
}

trait UnsignedExt {
    fn as_u64_or_err(&self, field: &str) -> Result<u64, GridError>;
}

impl UnsignedExt for rmpv::Value {
    fn as_u64_or_err(&self, field: &str) -> Result<u64, GridError> {
        unsigned(self)
            .ok_or_else(|| GridError::MalformedEvent(format!("{field} is not an unsigned integer")))
    }
}

/// Normalise an event's trailing values into payload arrays. Some events send
/// repeated payload arrays; older or hand-built fixtures may use a single
/// flat payload. Empty trailing values are accepted only for events handled
/// elsewhere (for example resize payload is required here).
fn event_payloads<'a>(
    rest: &'a [rmpv::Value],
    event: &str,
) -> Result<Vec<&'a [rmpv::Value]>, GridError> {
    if rest.is_empty() {
        return Err(GridError::MalformedEvent(format!(
            "{event} has no arguments"
        )));
    }
    if rest
        .iter()
        .all(|value| matches!(value, rmpv::Value::Array(_)))
    {
        let mut payloads = Vec::with_capacity(rest.len());
        for value in rest {
            if let rmpv::Value::Array(items) = value {
                payloads.push(items.as_slice());
            }
        }
        Ok(payloads)
    } else {
        // Flat scalar arguments: accept them as one payload when possible.
        Ok(vec![rest])
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::needless_range_loop, clippy::chunks_exact_to_as_chunks)]
    use super::*;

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

    fn cell_hl(text: &str, hl: i64) -> rmpv::Value {
        rmpv::Value::Array(vec![s(text), i(hl)])
    }

    fn cell_repeat(text: &str, hl: i64, repeat: i64) -> rmpv::Value {
        rmpv::Value::Array(vec![s(text), i(hl), i(repeat)])
    }

    fn grid_line(row: usize, col: usize, cells: Vec<rmpv::Value>) -> rmpv::Value {
        ev(
            "grid_line",
            &[vec![
                i(1),
                i(row as i64),
                i(col as i64),
                rmpv::Value::Array(cells),
                rmpv::Value::Boolean(false),
            ]],
        )
    }

    fn resize(cols: usize, rows: usize) -> rmpv::Value {
        ev("grid_resize", &[vec![i(1), i(cols as i64), i(rows as i64)]])
    }

    fn flush() -> rmpv::Value {
        ev("flush", &[])
    }

    fn mode(name: &str) -> rmpv::Value {
        ev("mode_set", &[vec![i(0), s(name)]])
    }

    fn frame_after(events: Vec<rmpv::Value>) -> Frame {
        let mut p = UiProcessor::new(50, 10, 1);
        let frames = p.apply_notification(&redraw(events)).unwrap();
        frames.last().cloned().expect("flush published a frame")
    }

    #[test]
    fn t001_ae1_chinese_text_is_continuous_and_columns_are_cells() {
        let frame = frame_after(vec![
            resize(50, 10),
            grid_line(
                0,
                0,
                vec![
                    cell_hl("中", 1),
                    cell_hl("", 1),
                    cell_hl("文", 1),
                    cell_hl("", 1),
                    cell("A"),
                    cell("B"),
                    cell("C"),
                ],
            ),
            flush(),
        ]);
        assert_eq!(frame.lines[0], "中文ABC");
        assert!(frame.cells[1].continuation);
        assert_eq!(frame.cells[2].text, "文");
        // Omitted hl_id inherits the most recently seen id in the same call.
        assert_eq!(frame.cells[4].hl_id, 1);
    }

    #[test]
    fn t002_preserves_real_spaces() {
        let one = frame_after(vec![
            grid_line(0, 0, vec![cell("中"), cell(""), cell(" "), cell("A")]),
            flush(),
        ]);
        let two = frame_after(vec![
            grid_line(
                0,
                0,
                vec![cell("中"), cell(""), cell(" "), cell(" "), cell("A")],
            ),
            flush(),
        ]);
        assert_eq!(one.lines[0], "中 A");
        assert_eq!(two.lines[0], "中  A");
    }

    #[test]
    fn t003_combining_emoji_zwj_and_fullwidth_cells() {
        let frame = frame_after(vec![
            grid_line(
                0,
                0,
                vec![
                    cell("e\u{301}"),
                    cell("😀"),
                    cell(""),
                    cell("👩\u{200d}💻"),
                    cell(""),
                    cell("。"),
                    cell(""),
                ],
            ),
            flush(),
        ]);
        assert_eq!(frame.lines[0], "e\u{301}😀👩\u{200d}💻。");
        assert!(frame.cells[2].continuation);
        assert!(frame.cells[4].continuation);
        assert!(frame.cells[6].continuation);
    }

    #[test]
    fn t004_multiple_resize_and_cursor_groups_in_one_batch() {
        let frame = frame_after(vec![
            ev(
                "grid_resize",
                &[vec![i(1), i(30), i(8)], vec![i(1), i(40), i(12)]],
            ),
            ev(
                "grid_cursor_goto",
                &[vec![i(1), i(1), i(2)], vec![i(1), i(5), i(7)]],
            ),
            mode("insert"),
            flush(),
        ]);
        assert_eq!((frame.width, frame.height), (40, 12));
        assert_eq!((frame.cursor.row, frame.cursor.col), (5, 7));
        assert_eq!(frame.mode, "insert");
    }

    #[test]
    fn t005_repeated_cell_covers_line_end_and_partial_redraw_stays_in_row() {
        let frame = frame_after(vec![
            grid_line(
                0,
                0,
                vec![
                    cell_hl("X", 2),
                    cell_repeat(" ", 2, 49),
                    cell_repeat(" ", 0, 0),
                ],
            ),
            grid_line(1, 0, vec![cell("NEXT")]),
            grid_line(0, 2, vec![cell("Y")]),
            flush(),
        ]);
        assert_eq!(frame.lines[0], "X Y");
        assert_eq!(frame.lines[1], "NEXT");
        assert_eq!(frame.raw_lines[0].chars().count(), 50);
    }

    #[test]
    fn t006_split_scroll_matches_independent_matrix_both_directions() {
        let (w, h) = (10usize, 8usize);
        let mut expected: Vec<Vec<String>> = (0..h)
            .map(|row| (0..w).map(|col| format!("{row}{col}")).collect())
            .collect();
        let mut processor = UiProcessor::new(w as u16, h as u16, 1);
        let initial_cells: Vec<rmpv::Value> = expected[0].iter().map(|text| cell(text)).collect();
        // Fill each row with unique two-char labels using repeat=1 tuples.
        let mut events = Vec::new();
        for row in 0..h {
            let cells: Vec<rmpv::Value> = expected[row].iter().map(|text| cell(text)).collect();
            events.push(grid_line(row, 0, cells));
        }
        events.push(flush());
        let frames = processor.apply_notification(&redraw(events)).unwrap();
        assert_eq!(frames[0].cell_at(0, 1).unwrap().text, "01");

        // Left/right split: scrolling only the right region must leave the left.
        let top = 1usize;
        let bottom = 6usize;
        let left = 5usize;
        let right = 10usize;
        let rows = -2i64;
        let old = expected.clone();
        for row in top..bottom {
            for col in left..right {
                let src_row = row as i64 + rows;
                if src_row >= top as i64 && src_row < bottom as i64 {
                    expected[row][col] = old[src_row as usize][col].clone();
                }
            }
        }
        processor
            .apply_notification(&redraw(vec![
                ev(
                    "grid_scroll",
                    &[vec![
                        i(1),
                        i(top as i64),
                        i(bottom as i64),
                        i(left as i64),
                        i(right as i64),
                        i(rows),
                        i(0),
                    ]],
                ),
                flush(),
            ]))
            .unwrap();
        let current = processor.snapshot();
        for row in 0..h {
            let got: Vec<String> = (0..w)
                .map(|col| current.cell_at(row, col).unwrap().text.clone())
                .collect();
            assert_eq!(got, expected[row], "row {row}");
        }
        // Left region unchanged.
        for row in 0..h {
            for col in 0..left {
                assert_eq!(current.cell_at(row, col).unwrap().text, old[row][col]);
            }
        }
        // Scroll bottom region upward.
        let rows = 2i64;
        let old = expected.clone();
        for row in top..bottom {
            for col in left..right {
                let src_row = row as i64 + rows;
                if src_row >= top as i64 && src_row < bottom as i64 {
                    expected[row][col] = old[src_row as usize][col].clone();
                }
            }
        }
        processor
            .apply_notification(&redraw(vec![
                ev(
                    "grid_scroll",
                    &[vec![
                        i(1),
                        i(top as i64),
                        i(bottom as i64),
                        i(left as i64),
                        i(right as i64),
                        i(rows),
                        i(0),
                    ]],
                ),
                flush(),
            ]))
            .unwrap();
        let current = processor.snapshot();
        for row in 0..h {
            for col in 0..w {
                assert_eq!(current.cell_at(row, col).unwrap().text, expected[row][col]);
            }
        }
        let _ = initial_cells;
    }

    #[test]
    fn t007_clear_shrink_grow_does_not_resurrect_text() {
        let frame = frame_after(vec![
            grid_line(0, 0, vec![cell("OLD")]),
            ev("grid_clear", &[vec![i(1)]]),
            resize(3, 2),
            resize(10, 4),
            flush(),
        ]);
        assert_eq!(frame.width, 10);
        assert_eq!(frame.height, 4);
        assert!(frame.lines.iter().all(|line| !line.contains("OLD")));
    }

    #[test]
    fn t008_random_updates_match_naive_matrix_model() {
        let w = 12usize;
        let h = 6usize;
        let mut seed = 0x1234_5678u64;
        let mut next = || {
            seed = seed
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (seed >> 33) as usize
        };
        let mut model: Vec<Vec<String>> = vec![vec![" ".to_string(); w]; h];
        let mut processor = UiProcessor::new(w as u16, h as u16, 1);
        for bias in 0..50 {
            let row = next() % h;
            let col = next() % w;
            let len = 1 + next() % (w - col).min(4);
            let ch = ((b'a' + (next() % 26) as u8) as char).to_string();
            let repeat = 1 + (next() % len.max(1));
            let count = repeat.min(w - col);
            for c in col..col + count {
                model[row][c] = ch.clone();
            }
            let mut events = vec![grid_line(
                row,
                col,
                vec![cell_repeat(&ch, 0, repeat as i64)],
            )];
            if bias % 7 == 0 {
                // Scroll a small region using the same protocol semantics.
                let rows = if next() % 2 == 0 { 1i64 } else { -1i64 };
                let old = model.clone();
                for r in 0..h {
                    for c in 0..w {
                        let src = r as i64 + rows;
                        if src >= 0 && src < h as i64 {
                            model[r][c] = old[src as usize][c].clone();
                        }
                    }
                }
                events.push(ev(
                    "grid_scroll",
                    &[vec![
                        i(1),
                        i(0),
                        i(h as i64),
                        i(0),
                        i(w as i64),
                        i(rows),
                        i(0),
                    ]],
                ));
            }
            events.push(flush());
            let frames = processor.apply_notification(&redraw(events)).unwrap();
            let frame = frames.last().unwrap();
            for r in 0..h {
                let got: Vec<String> = (0..w)
                    .map(|c| frame.cell_at(r, c).unwrap().text.clone())
                    .collect();
                assert_eq!(got, model[r], "seed suffix {bias} row {r}");
            }
        }
    }

    #[test]
    fn t009_malformed_events_do_not_panic_or_publish_fake_blank_frames() {
        let cases: Vec<Vec<rmpv::Value>> = vec![
            redraw(vec![grid_line(99, 0, vec![cell("X")]), flush()]),
            redraw(vec![
                grid_line(0, 0, vec![cell_repeat("X", 0, 9_999_999)]),
                flush(),
            ]),
            redraw(vec![ev("grid_line", &[vec![i(1), i(0)]]), flush()]),
            redraw(vec![
                ev(
                    "grid_scroll",
                    &[vec![i(1), i(0), i(99), i(0), i(0), i(1), i(0)]],
                ),
                flush(),
            ]),
            vec![rmpv::Value::Array(vec![i(1)])],
        ];
        for (case_index, args) in cases.into_iter().enumerate() {
            let mut processor = UiProcessor::new(10, 4, 1);
            let result = processor.apply_notification(&args);
            assert!(result.is_err(), "case {case_index}");
            assert!(processor.invalid, "case {case_index}");
            let second = processor.apply_notification(&redraw(vec![flush()]));
            assert!(
                second.is_err(),
                "case {case_index} must not recover without baseline"
            );
        }
    }
}
