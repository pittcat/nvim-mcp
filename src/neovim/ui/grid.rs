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

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use unicode_segmentation::UnicodeSegmentation;

/// Validated zero-based right-open rectangle inside a frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameRegion {
    pub row: usize,
    pub col: usize,
    pub width: usize,
    pub height: usize,
}

impl FrameRegion {
    pub fn to_json(self) -> Value {
        serde_json::json!({
            "row": self.row,
            "col": self.col,
            "width": self.width,
            "height": self.height,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RegionError {
    InvalidDimensions(String),
    OutOfBounds(String),
    Boundary(String),
}

impl RegionError {
    pub fn code(&self) -> &'static str {
        match self {
            RegionError::InvalidDimensions(_) => "invalid_region",
            RegionError::OutOfBounds(_) => "region_out_of_bounds",
            RegionError::Boundary(_) => "region_boundary",
        }
    }

    pub fn message(&self) -> &str {
        match self {
            RegionError::InvalidDimensions(message)
            | RegionError::OutOfBounds(message)
            | RegionError::Boundary(message) => message,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TextAtError {
    Boundary(String),
    OutOfBounds(String),
    Mismatch { actual: String, reason: String },
}

impl TextAtError {
    pub fn code(&self) -> &'static str {
        match self {
            TextAtError::Boundary(_) => "wide_char_boundary",
            TextAtError::OutOfBounds(_) => "text_coordinate_out_of_bounds",
            TextAtError::Mismatch { .. } => "text_at_mismatch",
        }
    }

    pub fn message(&self) -> String {
        match self {
            TextAtError::Boundary(message) | TextAtError::OutOfBounds(message) => message.clone(),
            TextAtError::Mismatch { reason, .. } => reason.clone(),
        }
    }
}

/// Bounded excerpt of a frame (or region) used as failure evidence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrameExcerpt {
    pub lines: Vec<String>,
    pub truncated: bool,
    pub total_lines: usize,
}

impl FrameExcerpt {
    pub fn text(&self) -> String {
        self.lines.join("\n")
    }
}

/// Maximum supported grid width (columns).
pub const MAX_GRID_COLS: usize = 500;
/// Maximum supported grid height (rows).
pub const MAX_GRID_ROWS: usize = 200;
/// Primary grid id used by a single-grid UI attachment.
pub const PRIMARY_GRID: i64 = 1;
/// Upper bound for a single notification batch of events (guards allocation).
pub const MAX_EVENTS_PER_NOTIFICATION: usize = 65_536;

/// Truncate a string to at most `max_bytes` bytes on a UTF-8 boundary.
pub fn truncate_utf8(input: &str, max_bytes: usize) -> String {
    if input.len() <= max_bytes {
        return input.to_string();
    }
    if max_bytes == 0 {
        return String::new();
    }
    let mut end = max_bytes.min(input.len());
    while end > 0 && !input.is_char_boundary(end) {
        end -= 1;
    }
    input[..end].to_string()
}

/// Maximum highlight attribute definitions retained by one processor generation.
pub const MAX_PROCESSOR_ATTRS: usize = 4096;
/// Maximum `hl_group_set` hint entries retained by one processor generation.
pub const MAX_PROCESSOR_GROUP_HINTS: usize = 4096;
/// Maximum deduplicated color warnings kept per processor generation.
const MAX_COLOR_WARNINGS: usize = 16;

/// Default colors announced by `default_colors_set`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DefaultColors {
    pub foreground: Option<u32>,
    pub background: Option<u32>,
    pub special: Option<u32>,
    pub cterm_foreground: Option<u32>,
    pub cterm_background: Option<u32>,
}

/// One RGB/cterm highlight attribute definition frozen into a frame.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HighlightAttr {
    pub foreground: Option<u32>,
    pub background: Option<u32>,
    pub special: Option<u32>,
    pub cterm_foreground: Option<u32>,
    pub cterm_background: Option<u32>,
    pub reverse: bool,
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub undercurl: bool,
    pub underdouble: bool,
    pub underdotted: bool,
    pub underdashed: bool,
    pub strikethrough: bool,
    pub standout: bool,
    pub nocombine: bool,
    pub blink: bool,
    pub dim: bool,
    pub altfont: bool,
    pub blend: Option<u32>,
    pub url: Option<String>,
}

impl HighlightAttr {
    pub fn approx_bytes(&self) -> usize {
        64 + self.url.as_ref().map(|url| url.len() + 8).unwrap_or(0)
    }
}

/// Color data frozen with one frame at flush time.
///
/// Only definitions referenced by the frame are retained so later redefinitions
/// can never change how an older frame is interpreted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrameColors {
    pub default_colors: Option<DefaultColors>,
    pub attributes: BTreeMap<u64, HighlightAttr>,
    pub group_to_attr: BTreeMap<String, u64>,
    pub complete: bool,
    pub missing_ids: Vec<u64>,
    pub reason: Option<String>,
    pub warnings: Vec<String>,
}

impl FrameColors {
    pub fn approx_bytes(&self) -> usize {
        let defaults = self.default_colors.map(|_| 40).unwrap_or(0);
        let attributes: usize = self
            .attributes
            .values()
            .map(|attr| 16 + attr.approx_bytes())
            .sum();
        let groups: usize = self.group_to_attr.keys().map(|name| name.len() + 24).sum();
        let missing = self.missing_ids.len() * 8;
        let text = self
            .reason
            .as_ref()
            .map(|reason| reason.len() + 8)
            .unwrap_or(0)
            + self
                .warnings
                .iter()
                .map(|warning| warning.len() + 8)
                .sum::<usize>();
        defaults + attributes + groups + missing + text + 64
    }
}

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
    /// Source label, for example `observed`, `pty` or `kitty`.
    pub source: String,
    /// Optional basic evidence about the attachment.
    pub basis: String,
    /// False when the source cannot report a trusted cursor position.
    pub cursor_available: bool,
    /// How screen columns were derived: `grid`, `vt` or `text_grapheme_width`.
    pub columns_source: String,
    /// Highlight attribute table and default colors frozen at flush time.
    /// `None` for terminal frames, which do not carry UI attribute definitions.
    pub colors: Option<FrameColors>,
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
        let colors = self
            .colors
            .as_ref()
            .map(FrameColors::approx_bytes)
            .unwrap_or(0);
        cells + lines + raw + colors + 256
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

    /// Validate a zero-based right-open region. Cutting the start or end of a
    /// wide-character continuation cell is a boundary error, never a silent
    /// expansion or truncation.
    pub fn validate_region(
        &self,
        row: i64,
        col: i64,
        width: i64,
        height: i64,
    ) -> Result<FrameRegion, RegionError> {
        if width <= 0 || height <= 0 {
            return Err(RegionError::InvalidDimensions(format!(
                "region width and height must be positive (got {width}x{height})"
            )));
        }
        if row < 0 || col < 0 {
            return Err(RegionError::OutOfBounds(format!(
                "region row and col must be non-negative (got row {row}, col {col})"
            )));
        }
        let row_u = usize::try_from(row)
            .map_err(|_| RegionError::OutOfBounds(format!("region row {row} is out of range")))?;
        let col_u = usize::try_from(col)
            .map_err(|_| RegionError::OutOfBounds(format!("region col {col} is out of range")))?;
        let width_u = usize::try_from(width).map_err(|_| {
            RegionError::OutOfBounds(format!("region width {width} is out of range"))
        })?;
        let height_u = usize::try_from(height).map_err(|_| {
            RegionError::OutOfBounds(format!("region height {height} is out of range"))
        })?;
        let end_row = row_u
            .checked_add(height_u)
            .ok_or_else(|| RegionError::OutOfBounds("region row range overflows".to_string()))?;
        let end_col = col_u
            .checked_add(width_u)
            .ok_or_else(|| RegionError::OutOfBounds("region column range overflows".to_string()))?;
        if end_row > usize::from(self.height) || end_col > usize::from(self.width) {
            return Err(RegionError::OutOfBounds(format!(
                "region ({row}+{height}, {col}+{width}) exceeds frame {}x{}",
                self.width, self.height
            )));
        }
        for current_row in row_u..end_row {
            if let Some(cell) = self.cell_at(current_row, col_u)
                && cell.continuation
            {
                return Err(RegionError::Boundary(format!(
                    "region starts inside a wide-character continuation cell at row {current_row}, col {col_u}"
                )));
            }
            if end_col < usize::from(self.width)
                && let Some(cell) = self.cell_at(current_row, end_col)
                && cell.continuation
            {
                return Err(RegionError::Boundary(format!(
                    "region ends inside a wide-character continuation cell at row {current_row}, col {end_col}"
                )));
            }
        }
        Ok(FrameRegion {
            row: row_u,
            col: col_u,
            width: width_u,
            height: height_u,
        })
    }

    /// Exact text rows of a region, preserving spaces inside the rectangle.
    pub fn region_lines(&self, region: FrameRegion) -> Vec<String> {
        let mut lines = Vec::with_capacity(region.height);
        for row in region.row..region.row + region.height {
            let mut line = String::new();
            for col in region.col..region.col + region.width {
                if let Some(cell) = self.cell_at(row, col)
                    && !cell.continuation
                {
                    line.push_str(&cell.text);
                }
            }
            lines.push(line);
        }
        lines
    }

    /// Collect display columns starting at `col`, skipping continuation cells,
    /// until the requested number of display columns is reached.
    pub fn collect_columns(
        &self,
        row: usize,
        start: usize,
        columns: usize,
    ) -> Result<String, RegionError> {
        let mut text = String::new();
        let mut col = start;
        let end = start
            .checked_add(columns)
            .ok_or_else(|| RegionError::OutOfBounds("column range overflows".to_string()))?;
        if end > usize::from(self.width) {
            return Err(RegionError::OutOfBounds(format!(
                "columns {start}..{end} exceed frame width {}",
                self.width
            )));
        }
        if let Some(cell) = self.cell_at(row, start)
            && cell.continuation
        {
            return Err(RegionError::Boundary(format!(
                "column {start} at row {row} is a wide-character continuation cell"
            )));
        }
        while col < end {
            let Some(cell) = self.cell_at(row, col) else {
                break;
            };
            if cell.continuation {
                return Err(RegionError::Boundary(format!(
                    "columns {start}..{end} end inside a wide character at row {row}"
                )));
            }
            text.push_str(&cell.text);
            col += 1;
            while col < usize::from(self.width)
                && self.cell_at(row, col).is_some_and(|cell| cell.continuation)
            {
                col += 1;
            }
        }
        Ok(text)
    }

    fn row_tail(&self, row: usize, start: usize) -> String {
        let mut text = String::new();
        if row >= usize::from(self.height) {
            return text;
        }
        for col in start..usize::from(self.width) {
            if let Some(cell) = self.cell_at(row, col)
                && !cell.continuation
            {
                text.push_str(&cell.text);
            }
        }
        text.trim_end_matches(' ').to_string()
    }

    /// Literal continuous-text match starting at a display column. Starting or
    /// ending inside a wide-character continuation cell is a boundary error.
    pub fn text_at(&self, row: usize, col: usize, expected: &str) -> Result<usize, TextAtError> {
        if expected.is_empty() {
            return Err(TextAtError::OutOfBounds(
                "text_at must not be empty".to_string(),
            ));
        }
        if row >= usize::from(self.height) || col >= usize::from(self.width) {
            return Err(TextAtError::OutOfBounds(format!(
                "text_at ({row}, {col}) is outside frame {}x{}",
                self.width, self.height
            )));
        }
        if let Some(cell) = self.cell_at(row, col)
            && cell.continuation
        {
            return Err(TextAtError::Boundary(format!(
                "text_at starts inside a wide-character continuation cell at row {row}, col {col}"
            )));
        }
        let mut cursor = col;
        for grapheme in expected.graphemes(true) {
            if cursor >= usize::from(self.width) {
                return Err(TextAtError::Mismatch {
                    actual: self.row_tail(row, col),
                    reason: format!(
                        "row {row} ended before the expected text at display column {cursor}"
                    ),
                });
            }
            let Some(cell) = self.cell_at(row, cursor) else {
                return Err(TextAtError::Mismatch {
                    actual: self.row_tail(row, col),
                    reason: format!("missing cell at row {row}, col {cursor}"),
                });
            };
            if cell.continuation {
                return Err(TextAtError::Boundary(format!(
                    "expected text spans into a wide-character continuation cell at row {row}, col {cursor}"
                )));
            }
            if cell.text != grapheme {
                return Err(TextAtError::Mismatch {
                    actual: self.row_tail(row, col),
                    reason: format!(
                        "expected {grapheme:?} at row {row}, col {cursor}, found {:?}",
                        cell.text
                    ),
                });
            }
            cursor += 1;
            while cursor < usize::from(self.width)
                && self
                    .cell_at(row, cursor)
                    .is_some_and(|next| next.continuation)
            {
                cursor += 1;
            }
        }
        Ok(cursor)
    }

    /// Bounded excerpt (max lines and bytes) preserving UTF-8 boundaries and
    /// never including text outside a requested region.
    pub fn excerpt(
        &self,
        region: Option<FrameRegion>,
        max_lines: usize,
        max_bytes: usize,
    ) -> FrameExcerpt {
        let source: Vec<String> = match region {
            Some(region) => self.region_lines(region),
            None => self.lines.clone(),
        };
        let total_lines = source.len();
        let mut lines = Vec::new();
        let mut used = 0usize;
        let mut truncated = false;
        for line in source {
            if lines.len() >= max_lines {
                truncated = true;
                break;
            }
            let cost = line.len() + 1;
            if used + cost > max_bytes {
                let remaining = max_bytes.saturating_sub(used);
                let clipped = truncate_utf8(&line, remaining);
                truncated = true;
                if !clipped.is_empty() && lines.len() < max_lines {
                    lines.push(clipped);
                }
                break;
            }
            used += cost;
            lines.push(line);
        }
        FrameExcerpt {
            lines,
            truncated,
            total_lines,
        }
    }

    /// Region-scoped page payload returned by a `screen` step. Keeps a fixed
    /// frame reference and includes the validated range.
    pub fn region_json(
        &self,
        region: FrameRegion,
        cursor: usize,
        limit: Option<usize>,
        max_bytes: usize,
    ) -> Value {
        let all_lines = self.region_lines(region);
        let total = all_lines.len();
        let start = cursor.min(total);
        let max_lines = limit.unwrap_or(total.saturating_sub(start)).max(1);
        let mut returned = Vec::new();
        let mut used = 0usize;
        let mut next = start;
        let mut truncated_line = false;
        while next < total && returned.len() < max_lines {
            let line = &all_lines[next];
            let cost = line.len() + 8;
            if !returned.is_empty() && used + cost > max_bytes {
                break;
            }
            if returned.is_empty() && cost > max_bytes {
                returned.push(truncate_utf8(line, max_bytes.saturating_sub(32)));
                truncated_line = true;
                next += 1;
                break;
            }
            returned.push(line.clone());
            used += cost;
            next += 1;
        }
        let next_cursor = (next < total).then_some(next);
        let mut payload = serde_json::json!({
            "frame_id": self.frame_id,
            "seq": self.seq,
            "generation": self.generation,
            "source": self.source,
            "basis": self.basis,
            "backend": self.source,
            "width": region.width,
            "height": region.height,
            "size": { "width": region.width, "height": region.height },
            "frame_size": self.size_json(),
            "row_count": region.height,
            "range": region.to_json(),
            "region": region.to_json(),
            "lines": returned,
            "cursor": if self.cursor_available {
                serde_json::json!({ "row": self.cursor.row, "col": self.cursor.col })
            } else {
                Value::Null
            },
            "cursor_available": self.cursor_available,
            "columns_source": self.columns_source,
            "mode": self.mode,
            "page": {
                "cursor": start,
                "limit": max_lines,
                "returned": next - start,
                "total": total,
                "next_cursor": next_cursor,
                "truncated_line": truncated_line,
            },
        });
        if truncated_line {
            payload["warnings"] = serde_json::json!([
                "a single region line exceeded the text budget and was shortened on a character boundary"
            ]);
        }
        payload
    }

    /// True when two frames show the same visible state. Used to avoid
    /// publishing duplicate frames for repeated static reads.
    pub fn content_eq(&self, other: &Frame) -> bool {
        self.width == other.width
            && self.height == other.height
            && self.lines == other.lines
            && self.raw_lines == other.raw_lines
            && self.mode == other.mode
            && self.cursor_available == other.cursor_available
            && self.columns_source == other.columns_source
            && self.colors == other.colors
            && (!self.cursor_available || self.cursor == other.cursor)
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
            "cursor": if self.cursor_available {
                serde_json::json!({ "row": self.cursor.row, "col": self.cursor.col })
            } else {
                Value::Null
            },
            "cursor_available": self.cursor_available,
            "columns_source": self.columns_source,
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
                returned.push(truncate_utf8(line, max_bytes.saturating_sub(32)));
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
            "cursor": if self.cursor_available {
                serde_json::json!({ "row": self.cursor.row, "col": self.cursor.col })
            } else {
                Value::Null
            },
            "cursor_available": self.cursor_available,
            "columns_source": self.columns_source,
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
    /// Latest default colors announced for this generation.
    pub default_colors: Option<DefaultColors>,
    /// Latest highlight attribute definitions for this generation.
    pub attrs: HashMap<u64, HighlightAttr>,
    /// `hl_group_set` associations used only as correlation clues.
    pub group_to_attr: BTreeMap<String, u64>,
    /// Attribute ids whose latest definition was invalid and removed.
    pub invalid_attr_ids: HashSet<u64>,
    /// Set when color tracking is disabled for the rest of this generation.
    pub color_disabled_reason: Option<String>,
    /// Deduplicated color-tracking warnings for this generation.
    pub color_warnings: Vec<String>,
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
            default_colors: None,
            attrs: HashMap::new(),
            group_to_attr: BTreeMap::new(),
            invalid_attr_ids: HashSet::new(),
            color_disabled_reason: None,
            color_warnings: Vec::new(),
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
                    "default_colors_set" => self.apply_default_colors_set(rest),
                    "hl_attr_define" => self.apply_hl_attr_define(rest),
                    "hl_group_set" => self.apply_hl_group_set(rest),
                    // Events for other grids (floats, message, popupmenu) and
                    // informational events do not alter the primary text grid.
                    "option_set"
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
            cursor_available: true,
            columns_source: "grid".to_string(),
            colors: Some(self.snapshot_colors()),
        }
    }

    fn warn_color(&mut self, message: impl Into<String>) {
        let message = message.into();
        if self
            .color_warnings
            .iter()
            .any(|existing| existing == &message)
        {
            return;
        }
        if self.color_warnings.len() < MAX_COLOR_WARNINGS {
            self.color_warnings.push(message);
        }
    }

    fn disable_color_tracking(&mut self, reason: impl Into<String>) {
        let reason = reason.into();
        if self.color_disabled_reason.is_none() {
            self.color_disabled_reason = Some(reason.clone());
            self.default_colors = None;
            self.attrs.clear();
            self.invalid_attr_ids.clear();
            self.group_to_attr.clear();
        }
        self.warn_color(reason);
    }

    fn apply_default_colors_set(&mut self, rest: &[rmpv::Value]) {
        if self.color_disabled_reason.is_some() {
            return;
        }
        let payloads = color_event_payloads(rest);
        if payloads.is_empty() {
            self.default_colors = None;
            self.warn_color("default_colors_set had no payload; default colors are unknown");
            return;
        }
        for payload in payloads {
            if payload.len() < 3 {
                self.default_colors = None;
                self.warn_color(
                    "default_colors_set requires foreground, background and special values; default colors are unknown",
                );
                continue;
            }
            let parsed = (|| -> Result<DefaultColors, String> {
                let foreground = parse_rgb_color(&payload[0], "default foreground")?;
                let background = parse_rgb_color(&payload[1], "default background")?;
                let special = parse_rgb_color(&payload[2], "default special")?;
                let cterm_foreground = payload
                    .get(3)
                    .map(|value| parse_cterm_index(value, "default cterm foreground"))
                    .transpose()?
                    .flatten();
                let cterm_background = payload
                    .get(4)
                    .map(|value| parse_cterm_index(value, "default cterm background"))
                    .transpose()?
                    .flatten();
                Ok(DefaultColors {
                    foreground,
                    background,
                    special,
                    cterm_foreground,
                    cterm_background,
                })
            })();
            match parsed {
                Ok(defaults) => self.default_colors = Some(defaults),
                Err(reason) => {
                    self.default_colors = None;
                    self.warn_color(format!(
                        "invalid default_colors_set event ({reason}); default colors are unknown"
                    ));
                }
            }
        }
    }

    fn apply_hl_attr_define(&mut self, rest: &[rmpv::Value]) {
        if self.color_disabled_reason.is_some() {
            return;
        }
        for payload in color_event_payloads(rest) {
            let Some(id) = payload.first().and_then(unsigned) else {
                self.disable_color_tracking(
                    "hl_attr_define lacked a numeric attribute id; color resolution disabled for this generation",
                );
                return;
            };
            if !self.attrs.contains_key(&id) && self.attrs.len() >= MAX_PROCESSOR_ATTRS {
                self.disable_color_tracking(format!(
                    "highlight attribute table limit of {MAX_PROCESSOR_ATTRS} exceeded; color resolution disabled for this generation"
                ));
                return;
            }
            match parse_hl_attr_payload(payload) {
                Ok(attr) => {
                    self.attrs.insert(id, attr);
                    self.invalid_attr_ids.remove(&id);
                }
                Err(reason) => {
                    // Drop both the previous definition for this id and the new
                    // one so a later frame can never reuse stale colors.
                    self.attrs.remove(&id);
                    self.invalid_attr_ids.insert(id);
                    self.warn_color(format!(
                        "invalid highlight attribute definition for id {id}: {reason}"
                    ));
                }
            }
        }
    }

    fn apply_hl_group_set(&mut self, rest: &[rmpv::Value]) {
        if self.color_disabled_reason.is_some() {
            return;
        }
        for payload in color_event_payloads(rest) {
            let Some(name) = payload.first().and_then(rmpv_string) else {
                self.warn_color("hl_group_set lacked a string group name");
                continue;
            };
            let Some(id) = payload.get(1).and_then(unsigned) else {
                self.warn_color(format!(
                    "hl_group_set for group '{name}' lacked a numeric attribute id"
                ));
                continue;
            };
            if !self.group_to_attr.contains_key(&name)
                && self.group_to_attr.len() >= MAX_PROCESSOR_GROUP_HINTS
            {
                self.warn_color(format!(
                    "hl_group_set hint table limit of {MAX_PROCESSOR_GROUP_HINTS} exceeded; further hints ignored"
                ));
                continue;
            }
            self.group_to_attr.insert(name, id);
        }
    }

    fn snapshot_colors(&self) -> FrameColors {
        if let Some(reason) = &self.color_disabled_reason {
            return FrameColors {
                default_colors: None,
                attributes: BTreeMap::new(),
                group_to_attr: BTreeMap::new(),
                complete: false,
                missing_ids: Vec::new(),
                reason: Some(reason.clone()),
                warnings: self.color_warnings.clone(),
            };
        }
        let mut referenced: BTreeSet<u64> = self.cells.iter().map(|cell| cell.hl_id).collect();
        referenced.insert(0);
        let mut attributes = BTreeMap::new();
        let mut missing_ids = Vec::new();
        for id in referenced {
            if id == 0 {
                if let Some(attr) = self.attrs.get(&0) {
                    attributes.insert(0, attr.clone());
                }
                continue;
            }
            match self.attrs.get(&id) {
                Some(attr) => {
                    attributes.insert(id, attr.clone());
                }
                None => missing_ids.push(id),
            }
        }
        let known_ids: HashSet<u64> = attributes
            .keys()
            .copied()
            .chain(missing_ids.iter().copied())
            .collect();
        let group_to_attr = self
            .group_to_attr
            .iter()
            .filter(|(_, id)| known_ids.contains(id))
            .map(|(name, id)| (name.clone(), *id))
            .collect();
        let complete = missing_ids.is_empty();
        let reason = if complete {
            None
        } else {
            Some(format!(
                "frame references highlight attribute ids without definitions: {missing_ids:?}"
            ))
        };
        FrameColors {
            default_colors: self.default_colors,
            attributes,
            group_to_attr,
            complete,
            missing_ids,
            reason,
            warnings: self.color_warnings.clone(),
        }
    }
}

fn color_event_payloads(rest: &[rmpv::Value]) -> Vec<&[rmpv::Value]> {
    if rest.is_empty() {
        return Vec::new();
    }
    if rest
        .iter()
        .all(|value| matches!(value, rmpv::Value::Array(_)))
    {
        return rest
            .iter()
            .filter_map(|value| match value {
                rmpv::Value::Array(items) => Some(items.as_slice()),
                _ => None,
            })
            .collect();
    }
    vec![rest]
}

fn parse_rgb_color(value: &rmpv::Value, field: &str) -> Result<Option<u32>, String> {
    match value {
        rmpv::Value::Nil => Ok(None),
        rmpv::Value::Integer(integer) => {
            let raw = if let Some(signed) = integer.as_i64() {
                if signed < 0 {
                    return Ok(None);
                }
                signed as u64
            } else if let Some(unsigned) = integer.as_u64() {
                unsigned
            } else {
                return Err(format!("{field} is not an integer"));
            };
            if raw > 0xFFFFFF {
                return Err(format!("{field} is outside 24-bit RGB range"));
            }
            Ok(Some(raw as u32))
        }
        _ => Err(format!("{field} is not an integer")),
    }
}

fn parse_cterm_index(value: &rmpv::Value, field: &str) -> Result<Option<u32>, String> {
    match value {
        rmpv::Value::Nil => Ok(None),
        rmpv::Value::Integer(integer) => {
            let raw = if let Some(signed) = integer.as_i64() {
                if signed < 0 {
                    return Ok(None);
                }
                signed as u64
            } else if let Some(unsigned) = integer.as_u64() {
                unsigned
            } else {
                return Err(format!("{field} is not an integer"));
            };
            if raw > u64::from(u32::MAX) {
                return Err(format!("{field} index is out of range"));
            }
            Ok(Some(raw as u32))
        }
        _ => Err(format!("{field} is not an integer")),
    }
}

fn parse_bool_field(value: &rmpv::Value, field: &str) -> Result<bool, String> {
    match value {
        rmpv::Value::Boolean(flag) => Ok(*flag),
        rmpv::Value::Integer(integer) => match integer.as_i64() {
            Some(0) => Ok(false),
            Some(1) => Ok(true),
            _ => Err(format!("{field} is not a boolean")),
        },
        rmpv::Value::Nil => Ok(false),
        _ => Err(format!("{field} is not a boolean")),
    }
}

fn set_style_flag(attr: &mut HighlightAttr, key: &str, enabled: bool) -> bool {
    let slot = match key {
        "reverse" | "inverse" => &mut attr.reverse,
        "bold" => &mut attr.bold,
        "italic" => &mut attr.italic,
        "underline" => &mut attr.underline,
        "undercurl" => &mut attr.undercurl,
        "underdouble" => &mut attr.underdouble,
        "underdotted" => &mut attr.underdotted,
        "underdashed" => &mut attr.underdashed,
        "strikethrough" => &mut attr.strikethrough,
        "standout" => &mut attr.standout,
        "nocombine" => &mut attr.nocombine,
        "blink" => &mut attr.blink,
        "dim" => &mut attr.dim,
        "altfont" => &mut attr.altfont,
        _ => return false,
    };
    if enabled {
        *slot = true;
    }
    true
}

fn parse_hl_attr_map(
    value: &rmpv::Value,
    attr: &mut HighlightAttr,
    cterm: bool,
) -> Result<(), String> {
    let rmpv::Value::Map(entries) = value else {
        return Err("attribute map is not a map".to_string());
    };
    for (key, value) in entries {
        let Some(key) = key.as_str() else {
            return Err("attribute map key is not a string".to_string());
        };
        match key {
            "foreground" | "background" | "special" => {
                if cterm {
                    if key != "special" {
                        let parsed = parse_cterm_index(value, key)?;
                        if key == "foreground" {
                            attr.cterm_foreground = parsed;
                        } else {
                            attr.cterm_background = parsed;
                        }
                    }
                } else {
                    let parsed = parse_rgb_color(value, key)?;
                    match key {
                        "foreground" => attr.foreground = parsed,
                        "background" => attr.background = parsed,
                        _ => attr.special = parsed,
                    }
                }
            }
            "blend" => {
                if !cterm {
                    attr.blend = parse_cterm_index(value, "blend")?;
                }
            }
            "url" => {
                if !cterm {
                    if let Some(text) = value.as_str() {
                        attr.url = Some(text.to_string());
                    } else if value.is_nil() {
                        attr.url = None;
                    } else {
                        return Err("url attribute is not a string".to_string());
                    }
                }
            }
            other => {
                if set_style_flag(attr, other, false) {
                    let enabled = parse_bool_field(value, other)?;
                    if enabled {
                        set_style_flag(attr, other, true);
                    }
                }
            }
        }
    }
    Ok(())
}

fn parse_hl_attr_payload(payload: &[rmpv::Value]) -> Result<HighlightAttr, String> {
    if payload.len() < 2 {
        return Err("hl_attr_define requires an id and rgb attributes".to_string());
    }
    let mut attr = HighlightAttr::default();
    parse_hl_attr_map(&payload[1], &mut attr, false)?;
    if let Some(cterm_attrs) = payload.get(2)
        && !cterm_attrs.is_nil()
    {
        parse_hl_attr_map(cterm_attrs, &mut attr, true)?;
    }
    Ok(attr)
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
    fn t003b_two_partial_batches_then_flush_publish_final_characters_in_order() {
        let mut processor = UiProcessor::new(20, 2, 1);
        let first = redraw(vec![
            grid_line(0, 0, vec![cell("A"), cell("B")]),
            grid_line(1, 0, vec![cell("X"), cell("Y")]),
        ]);
        let second = redraw(vec![
            grid_line(0, 1, vec![cell("C")]),
            grid_line(1, 1, vec![cell("Z")]),
        ]);
        assert!(
            processor.apply_notification(&first).unwrap().is_empty(),
            "no frame before flush"
        );
        assert!(
            processor.apply_notification(&second).unwrap().is_empty(),
            "no frame before flush"
        );
        let flushed = processor
            .apply_notification(&redraw(vec![flush()]))
            .unwrap();
        assert_eq!(flushed.len(), 1);
        assert_eq!(flushed[0].seq, 1);
        assert_eq!(flushed[0].lines[0], "AC");
        assert_eq!(flushed[0].lines[1], "XZ");

        let next = processor
            .apply_notification(&redraw(vec![
                grid_line(0, 0, vec![cell("N"), cell("E")]),
                grid_line(0, 2, vec![cell("W")]),
                flush(),
            ]))
            .unwrap();
        assert_eq!(next.len(), 1);
        assert_eq!(next[0].seq, 2, "frames stay ordered");
        assert_eq!(next[0].lines[0], "NEW");
        assert_eq!(next[0].lines[1], "XZ");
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

    fn frame_from_plain(lines: &[&str], width: u16, height: u16) -> Frame {
        let mut cells = vec![Cell::blank(0); usize::from(width) * usize::from(height)];
        for (row, line) in lines.iter().enumerate() {
            let mut col = 0usize;
            for grapheme in unicode_segmentation::UnicodeSegmentation::graphemes(*line, true) {
                let cell_width = unicode_width::UnicodeWidthStr::width(grapheme);
                if cell_width == 0 {
                    continue;
                }
                if col + cell_width > usize::from(width) {
                    break;
                }
                cells[row * usize::from(width) + col] = Cell::glyph(grapheme, 0);
                for offset in 1..cell_width {
                    cells[row * usize::from(width) + col + offset] = Cell::continuation(0);
                }
                col += cell_width;
            }
        }
        let mut raw_lines = Vec::new();
        let mut trimmed = Vec::new();
        for row in 0..usize::from(height) {
            let mut raw = String::new();
            for col in 0..usize::from(width) {
                let cell = &cells[row * usize::from(width) + col];
                if !cell.continuation {
                    raw.push_str(&cell.text);
                }
            }
            trimmed.push(raw.trim_end_matches(' ').to_string());
            raw_lines.push(raw);
        }
        Frame {
            frame_id: "sess:exp:g1:f1".to_string(),
            seq: 1,
            generation: 1,
            width,
            height,
            lines: trimmed,
            raw_lines,
            cursor: Cursor { row: 0, col: 0 },
            mode: "normal".to_string(),
            cells,
            source: "observed".to_string(),
            basis: "test".to_string(),
            cursor_available: true,
            columns_source: "grid".to_string(),
            colors: None,
        }
    }

    #[test]
    fn b1_b2_region_reads_preserve_spaces_and_reject_boundaries() {
        let frame = frame_from_plain(&["中文ABC  ", "  sentinel"], 12, 2);
        let region = frame.validate_region(0, 0, 7, 1).unwrap();
        assert_eq!(frame.region_lines(region), vec!["中文ABC"]);
        let trailing = frame.validate_region(0, 0, 9, 1).unwrap();
        assert_eq!(frame.region_lines(trailing), vec!["中文ABC  "]);
        let bottom_right = frame.validate_region(1, 2, 8, 1).unwrap();
        assert_eq!(frame.region_lines(bottom_right), vec!["sentinel"]);
        // Right-open boundary exactly at the frame edge succeeds.
        assert!(frame.validate_region(0, 0, 12, 2).is_ok());
        assert_eq!(
            frame.validate_region(0, 0, 0, 1).unwrap_err().code(),
            "invalid_region"
        );
        assert_eq!(
            frame.validate_region(0, 0, 1, 0).unwrap_err().code(),
            "invalid_region"
        );
        assert_eq!(
            frame.validate_region(0, -1, 1, 1).unwrap_err().code(),
            "region_out_of_bounds"
        );
        assert_eq!(
            frame.validate_region(0, 0, 13, 1).unwrap_err().code(),
            "region_out_of_bounds"
        );
        assert_eq!(
            frame.validate_region(0, 0, i64::MAX, 1).unwrap_err().code(),
            "region_out_of_bounds"
        );
        // Starting or ending inside a wide-character continuation cell fails.
        assert_eq!(
            frame.validate_region(0, 1, 1, 1).unwrap_err().code(),
            "region_boundary"
        );
        assert_eq!(
            frame.validate_region(0, 0, 1, 1).unwrap_err().code(),
            "region_boundary"
        );
        assert_eq!(
            frame.validate_region(0, 2, 1, 1).unwrap_err().code(),
            "region_boundary"
        );
    }

    #[test]
    fn b3_text_at_matches_literal_columns_and_rejects_continuations() {
        let frame = frame_from_plain(&["中文ABC"], 8, 1);
        assert!(frame.text_at(0, 0, "中文ABC").is_ok());
        assert_eq!(frame.text_at(0, 4, "ABC").unwrap(), 7);
        assert_eq!(frame.text_at(0, 0, "中").unwrap(), 2);
        assert!(frame.text_at(0, 2, "文AB").is_ok());
        assert!(matches!(
            frame.text_at(0, 1, "文"),
            Err(TextAtError::Boundary(_))
        ));
        match frame.text_at(0, 0, "中文AXC") {
            Err(TextAtError::Mismatch { actual, .. }) => assert!(actual.starts_with("中文ABC")),
            other => panic!("expected mismatch, got {other:?}"),
        }
        // Space preservation is literal.
        let spaced = frame_from_plain(&["A  B"], 6, 1);
        assert!(spaced.text_at(0, 0, "A  B").is_ok());
        assert!(spaced.text_at(0, 0, "A B").is_err());
    }

    #[test]
    fn content_eq_distinguishes_cursor_availability_and_column_source() {
        let base = frame_from_plain(&["same"], 8, 1);
        let mut untrusted = base.clone();
        untrusted.cursor_available = false;
        assert!(!base.content_eq(&untrusted));
        assert!(!untrusted.content_eq(&base));
        let mut other_source = base.clone();
        other_source.columns_source = "other".to_string();
        assert!(!base.content_eq(&other_source));
        let mut moved = base.clone();
        moved.cursor.col = 1;
        assert!(!base.content_eq(&moved));
        assert!(base.content_eq(&base.clone()));
    }

    #[test]
    fn page_json_long_multibyte_line_respects_byte_budget() {
        let long_line = "中".repeat(200);
        let frame = frame_from_plain(&[&long_line], 400, 1);
        // 64 bytes must not become 32 chars = 96 UTF-8 bytes.
        let page = frame.page_json(0, None, 64, None);
        let line = page["lines"][0].as_str().unwrap();
        assert!(line.len() <= 64, "line bytes {}", line.len());
        assert!(std::str::from_utf8(line.as_bytes()).is_ok());
        assert_eq!(page["page"]["truncated_line"], serde_json::json!(true));
        assert_eq!(page["warnings"].as_array().unwrap().len(), 1);

        let region = frame.validate_region(0, 0, 400, 1).unwrap();
        let region_page = frame.region_json(region, 0, None, 64);
        let line = region_page["lines"][0].as_str().unwrap();
        assert!(line.len() <= 64, "region line bytes {}", line.len());
        assert!(std::str::from_utf8(line.as_bytes()).is_ok());
    }

    #[test]
    fn b8_excerpt_is_bounded_utf8_safe_and_region_scoped() {
        let long_line = "e\u{301}".repeat(500);
        let frame = frame_from_plain(&[&long_line, &long_line, &long_line], 500, 3);
        let excerpt = frame.excerpt(None, 5, 4096);
        assert!(excerpt.truncated);
        let text = excerpt.text();
        assert!(text.len() <= 4096);
        assert!(std::str::from_utf8(text.as_bytes()).is_ok());

        let many: Vec<String> = (0..8).map(|i| format!("row-{i}")).collect();
        let refs: Vec<&str> = many.iter().map(String::as_str).collect();
        let frame = frame_from_plain(&refs, 8, 8);
        let excerpt = frame.excerpt(None, 5, 4096);
        assert_eq!(excerpt.lines.len(), 5);
        assert!(excerpt.truncated);
        assert_eq!(excerpt.total_lines, 8);

        let sentinel_frame = frame_from_plain(&["visible", "SENTINEL"], 10, 2);
        let region = sentinel_frame.validate_region(0, 0, 7, 1).unwrap();
        let excerpt = sentinel_frame.excerpt(Some(region), 5, 4096);
        assert!(!excerpt.text().contains("SENTINEL"));
        assert!(excerpt.text().contains("visible"));
    }

    fn color_map(fields: &[(&str, rmpv::Value)]) -> rmpv::Value {
        rmpv::Value::Map(
            fields
                .iter()
                .map(|(key, value)| (rmpv::Value::from(*key), value.clone()))
                .collect(),
        )
    }

    fn default_colors_event(fg: i64, bg: i64, sp: i64) -> rmpv::Value {
        ev(
            "default_colors_set",
            &[vec![i(fg), i(bg), i(sp), i(-1), i(-1)]],
        )
    }

    fn attr_define(
        id: i64,
        rgb: &[(&str, rmpv::Value)],
        cterm: &[(&str, rmpv::Value)],
    ) -> rmpv::Value {
        ev(
            "hl_attr_define",
            &[vec![
                i(id),
                color_map(rgb),
                color_map(cterm),
                color_map(&[]),
            ]],
        )
    }

    fn attr_define_raw(id: i64, rgb: rmpv::Value, cterm: rmpv::Value) -> rmpv::Value {
        ev("hl_attr_define", &[vec![i(id), rgb, cterm, color_map(&[])]])
    }

    fn group_set(name: &str, id: i64) -> rmpv::Value {
        ev("hl_group_set", &[vec![s(name), i(id)]])
    }

    #[test]
    fn u4_k5_frames_freeze_referenced_attributes_at_flush() {
        let mut processor = UiProcessor::new(10, 3, 1);
        let events = vec![
            default_colors_event(0x111111, 0x222222, 0x333333),
            attr_define(
                1,
                &[
                    ("foreground", i(0xff0000)),
                    ("background", i(0x000000)),
                    ("bold", rmpv::Value::Boolean(true)),
                ],
                &[("foreground", i(2)), ("background", i(5))],
            ),
            attr_define(2, &[("foreground", i(0x00ff00))], &[]),
            attr_define(
                3,
                &[
                    ("foreground", i(0x0000ff)),
                    ("reverse", rmpv::Value::Boolean(true)),
                ],
                &[],
            ),
            group_set("Comment", 1),
            grid_line(0, 0, vec![cell_hl("A", 1), cell_hl("B", 3)]),
            flush(),
        ];
        let frames = processor.apply_notification(&redraw(events)).unwrap();
        assert_eq!(frames.len(), 1);
        let first = &frames[0];
        let colors = first.colors.as_ref().unwrap();
        assert!(colors.complete);
        assert!(colors.missing_ids.is_empty());
        let defaults = colors.default_colors.unwrap();
        assert_eq!(defaults.foreground, Some(0x111111));
        assert_eq!(defaults.background, Some(0x222222));
        assert_eq!(defaults.special, Some(0x333333));
        assert_eq!(defaults.cterm_foreground, None);
        assert_eq!(
            colors.attributes.len(),
            2,
            "only referenced attrs are frozen"
        );
        let first_attr = &colors.attributes[&1];
        assert_eq!(first_attr.foreground, Some(0xff0000));
        assert_eq!(first_attr.background, Some(0x000000));
        assert!(first_attr.bold);
        assert_eq!(first_attr.cterm_foreground, Some(2));
        assert_eq!(first_attr.cterm_background, Some(5));
        let reversed = &colors.attributes[&3];
        assert!(reversed.reverse);
        assert_eq!(reversed.foreground, Some(0x0000ff));
        assert_eq!(colors.group_to_attr.get("Comment"), Some(&1));

        // Redefinition between flushes produces no partial frame.
        let redefinition = redraw(vec![
            default_colors_event(0x444444, 0x555555, 0x666666),
            attr_define(1, &[("foreground", i(0x00ff00))], &[]),
        ]);
        assert!(
            processor
                .apply_notification(&redefinition)
                .unwrap()
                .is_empty()
        );
        assert_eq!(processor.attrs[&1].foreground, Some(0x00ff00));

        let frames = processor
            .apply_notification(&redraw(vec![flush()]))
            .unwrap();
        let second = &frames[0];
        let second_colors = second.colors.as_ref().unwrap();
        assert_eq!(
            second_colors.attributes[&1].foreground,
            Some(0x00ff00),
            "new frame uses the redefined attribute"
        );
        assert_eq!(
            second_colors.default_colors.unwrap().background,
            Some(0x555555)
        );
        assert_eq!(
            first.colors.as_ref().unwrap().attributes[&1].foreground,
            Some(0xff0000),
            "older frame keeps its frozen definition"
        );
        assert_eq!(
            first
                .colors
                .as_ref()
                .unwrap()
                .default_colors
                .unwrap()
                .background,
            Some(0x222222)
        );
    }

    #[test]
    fn u4_attributes_follow_scroll_clear_resize_repeat_and_wide_cells() {
        let mut processor = UiProcessor::new(8, 4, 1);
        let events = vec![
            default_colors_event(0x010101, 0x020202, 0x030303),
            attr_define(1, &[("foreground", i(0xff0000))], &[]),
            attr_define(2, &[("background", i(0x00ff00))], &[]),
            grid_line(
                0,
                0,
                vec![
                    cell_hl("中", 1),
                    cell_hl("", 1),
                    cell_hl("x", 2),
                    cell_repeat("y", 2, 2),
                ],
            ),
            grid_line(1, 0, vec![cell_hl("a", 1), cell("b")]),
            flush(),
        ];
        let frames = processor.apply_notification(&redraw(events)).unwrap();
        let frame = &frames[0];
        assert!(frame.cell_at(0, 1).unwrap().continuation);
        assert_eq!(frame.cell_at(0, 1).unwrap().hl_id, 1);
        assert_eq!(frame.cell_at(0, 4).unwrap().hl_id, 2);
        assert_eq!(
            frame.cell_at(1, 1).unwrap().hl_id,
            1,
            "a cell without an explicit id inherits the previous cell id"
        );
        let colors = frame.colors.as_ref().unwrap();
        assert_eq!(
            colors.attributes.keys().copied().collect::<Vec<_>>(),
            vec![1, 2]
        );

        // Scroll row 1 up to row 0: color attributes follow the moved cells.
        let frames = processor
            .apply_notification(&redraw(vec![
                ev(
                    "grid_scroll",
                    &[vec![i(1), i(0), i(2), i(0), i(8), i(1), i(0)]],
                ),
                flush(),
            ]))
            .unwrap();
        let scrolled = &frames[0];
        assert_eq!(scrolled.lines[0], "ab");
        assert_eq!(scrolled.cell_at(0, 0).unwrap().hl_id, 1);
        assert_eq!(scrolled.cell_at(0, 1).unwrap().hl_id, 1);
        let scrolled_colors = scrolled.colors.as_ref().unwrap();
        assert!(scrolled_colors.attributes.contains_key(&1));
        assert!(
            !scrolled_colors.attributes.contains_key(&2),
            "unreferenced definitions are not copied into the frame"
        );

        // Clear resets cells to attribute 0 and drops all attribute references.
        let frames = processor
            .apply_notification(&redraw(vec![ev("grid_clear", &[vec![i(1)]]), flush()]))
            .unwrap();
        let cleared = &frames[0];
        assert!(cleared.colors.as_ref().unwrap().attributes.is_empty());
        assert!(cleared.cell_at(0, 0).unwrap().hl_id == 0);

        // Resize copies cells and continuation cells with their ids.
        let frames = processor
            .apply_notification(&redraw(vec![
                grid_line(
                    0,
                    0,
                    vec![cell_hl("中", 1), cell_hl("", 1), cell_hl("x", 2)],
                ),
                flush(),
            ]))
            .unwrap();
        assert_eq!(frames[0].colors.as_ref().unwrap().attributes.len(), 2);
        let frames = processor
            .apply_notification(&redraw(vec![resize(5, 2), flush()]))
            .unwrap();
        let resized = &frames[0];
        assert_eq!(resized.cell_at(0, 0).unwrap().text, "中");
        assert_eq!(resized.cell_at(0, 0).unwrap().hl_id, 1);
        assert!(resized.cell_at(0, 1).unwrap().continuation);
        assert_eq!(resized.cell_at(0, 1).unwrap().hl_id, 1);
        assert_eq!(resized.cell_at(0, 2).unwrap().hl_id, 2);
        let resized_colors = resized.colors.as_ref().unwrap();
        assert_eq!(
            resized_colors
                .attributes
                .keys()
                .copied()
                .collect::<Vec<_>>(),
            vec![1, 2]
        );
    }

    #[test]
    fn u4_unknown_invalid_overflow_and_new_generation_never_reuse_colors() {
        // Unknown attribute id is reported, not invented.
        let mut processor = UiProcessor::new(4, 2, 1);
        let frames = processor
            .apply_notification(&redraw(vec![
                grid_line(0, 0, vec![cell_hl("z", 99)]),
                flush(),
            ]))
            .unwrap();
        let colors = frames[0].colors.as_ref().unwrap();
        assert!(!colors.complete);
        assert_eq!(colors.missing_ids, vec![99]);
        assert!(colors.attributes.is_empty());
        assert!(colors.reason.as_deref().unwrap_or_default().contains("99"));

        // Invalid redefinition removes the old definition for that id.
        let valid = redraw(vec![
            default_colors_event(0x111111, 0x222222, 0x333333),
            attr_define(1, &[("foreground", i(0xff0000))], &[]),
            grid_line(0, 0, vec![cell_hl("A", 1)]),
            flush(),
        ]);
        let frames = processor.apply_notification(&valid).unwrap();
        assert_eq!(
            frames[0].colors.as_ref().unwrap().attributes[&1].foreground,
            Some(0xff0000)
        );
        let invalid = redraw(vec![
            attr_define_raw(1, s("not-a-map"), color_map(&[])),
            flush(),
        ]);
        let frames = processor.apply_notification(&invalid).unwrap();
        let colors = frames[0].colors.as_ref().unwrap();
        assert!(!colors.complete);
        assert_eq!(colors.missing_ids, vec![1]);
        assert!(!colors.attributes.contains_key(&1));
        assert!(
            colors
                .warnings
                .iter()
                .any(|warning| warning.contains("invalid"))
        );

        // A malformed definition without an id disables color tracking.
        let malformed = redraw(vec![ev("hl_attr_define", &[vec![s("bad")]])]);
        processor.apply_notification(&malformed).unwrap();
        assert!(processor.color_disabled_reason.is_some());
        let frames = processor
            .apply_notification(&redraw(vec![flush()]))
            .unwrap();
        let colors = frames[0].colors.as_ref().unwrap();
        assert!(!colors.complete);
        assert!(colors.attributes.is_empty());
        assert!(colors.reason.as_deref().unwrap_or_default().contains("id"));

        // Invalid default_colors_set clears the previous defaults instead of
        // retaining stale values.
        let mut defaults_processor = UiProcessor::new(4, 2, 2);
        let ok = redraw(vec![default_colors_event(1, 2, 3), flush()]);
        let frames = defaults_processor.apply_notification(&ok).unwrap();
        assert!(frames[0].colors.as_ref().unwrap().default_colors.is_some());
        let bad = redraw(vec![
            ev(
                "default_colors_set",
                &[vec![s("bad"), i(0), i(0), i(-1), i(-1)]],
            ),
            flush(),
        ]);
        let frames = defaults_processor.apply_notification(&bad).unwrap();
        assert!(frames[0].colors.as_ref().unwrap().default_colors.is_none());

        // Attribute table overflow disables color resolution without old values.
        let mut overflow = UiProcessor::new(4, 2, 3);
        let mut events = vec![default_colors_event(1, 2, 3)];
        for id in 1..=(MAX_PROCESSOR_ATTRS as i64 + 1) {
            events.push(attr_define(id, &[("foreground", i(id))], &[]));
        }
        events.push(grid_line(0, 0, vec![cell_hl("z", 1)]));
        events.push(flush());
        let frames = overflow.apply_notification(&redraw(events)).unwrap();
        let colors = frames[0].colors.as_ref().unwrap();
        assert!(!colors.complete);
        assert!(colors.attributes.is_empty());
        assert!(colors.default_colors.is_none());
        assert!(overflow.attrs.is_empty());
        assert!(
            colors
                .reason
                .as_deref()
                .unwrap_or_default()
                .contains("limit"),
            "{:?}",
            colors.reason
        );
        assert_eq!(frames[0].lines[0], "z", "text remains readable");

        // A new generation starts with an empty attribute table (reconnect).
        let mut generation = UiProcessor::new(4, 2, 4);
        let defined = redraw(vec![
            attr_define(1, &[("foreground", i(0xff0000))], &[]),
            grid_line(0, 0, vec![cell_hl("q", 1)]),
            flush(),
        ]);
        generation.apply_notification(&defined).unwrap();
        let next_seq = generation.seq + 1;
        let mut reconnected = UiProcessor::with_start_seq(4, 2, 5, next_seq);
        let frames = reconnected
            .apply_notification(&redraw(vec![
                grid_line(0, 0, vec![cell_hl("q", 1)]),
                flush(),
            ]))
            .unwrap();
        let colors = frames[0].colors.as_ref().unwrap();
        assert!(!colors.complete);
        assert_eq!(colors.missing_ids, vec![1]);
        assert!(colors.attributes.is_empty());
    }
}
