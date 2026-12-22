//! Managed terminal ownership and evidence (P2, KTD7-KTD9).
//!
//! PTY and dedicated real-terminal sessions have separate ownership from the
//! temporary grid UI. Each handle owns its reader, writer and process lifetime;
//! independent observe/recover/capture paths can reach the terminal without
//! waiting for the experiment run lock or Neovim RPC.

pub mod capture;
pub mod kitty;
pub mod linux;
pub mod macos;
pub mod pty;
pub mod render;

use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};

use super::artifacts::{ArtifactError, ArtifactStore, ImageArtifact};
use crate::neovim::ui::UiRuntime;
use crate::neovim::ui::grid::{Cell, Cursor, Frame};
use pty::{PtySession, TerminalShutdown, WriteReport};
use render::{RenderReceipt, TerminalSnapshot, render_snapshot};

/// Convert a terminal snapshot into the shared immutable frame model. Blank
/// cells become spaces, continuation cells stay continuation cells, and the
/// line view trims trailing blanks while `raw_lines` keeps the full width.
pub fn frame_from_snapshot(
    snapshot: TerminalSnapshot,
    source: &str,
    basis: &str,
    columns_source: &str,
    cursor_available: bool,
) -> Frame {
    let width = snapshot.cols.max(1);
    let height = snapshot.rows.max(1);
    let mut cells = Vec::with_capacity(usize::from(width) * usize::from(height));
    let mut lines = Vec::with_capacity(usize::from(height));
    let mut raw_lines = Vec::with_capacity(usize::from(height));
    for row in 0..height {
        let mut raw = String::new();
        for col in 0..width {
            let cell = snapshot.cell(row, col);
            let (text, continuation) = match cell {
                Some(cell) if cell.continuation => (String::new(), true),
                Some(cell) if cell.text.is_empty() => (" ".to_string(), false),
                Some(cell) => (cell.text.clone(), false),
                None => (" ".to_string(), false),
            };
            if continuation {
                cells.push(Cell::continuation(0));
            } else {
                raw.push_str(&text);
                cells.push(Cell::glyph(text, 0));
            }
        }
        let trimmed = raw.trim_end_matches(' ').to_string();
        lines.push(trimmed);
        raw_lines.push(raw);
    }
    let cursor_known = cursor_available && snapshot.cursor.is_some();
    let (row, col) = snapshot.cursor.unwrap_or((0, 0));
    Frame {
        frame_id: String::new(),
        seq: 0,
        generation: 0,
        width,
        height,
        lines,
        raw_lines,
        cursor: Cursor { row, col },
        mode: "normal".to_string(),
        cells,
        source: source.to_string(),
        basis: basis.to_string(),
        cursor_available: cursor_known,
        columns_source: columns_source.to_string(),
        colors: None,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TerminalKind {
    Pty,
    Kitty,
}

impl TerminalKind {
    pub fn as_str(self) -> &'static str {
        match self {
            TerminalKind::Pty => "pty",
            TerminalKind::Kitty => "kitty",
        }
    }
}

pub enum TerminalInner {
    Pty(Arc<PtySession>),
    Kitty(Arc<kitty::KittySession>),
}

pub struct TerminalHandle {
    pub kind: TerminalKind,
    inner: TerminalInner,
}

impl std::fmt::Debug for TerminalHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TerminalHandle")
            .field("kind", &self.kind)
            .finish()
    }
}

#[derive(Debug)]
pub struct CaptureOutcome {
    pub artifact: Arc<ImageArtifact>,
    pub receipt_metadata: Value,
    pub warnings: Vec<String>,
}

impl TerminalHandle {
    pub fn pty(session: Arc<PtySession>) -> Self {
        Self {
            kind: TerminalKind::Pty,
            inner: TerminalInner::Pty(session),
        }
    }

    pub fn kitty(session: Arc<kitty::KittySession>) -> Self {
        Self {
            kind: TerminalKind::Kitty,
            inner: TerminalInner::Kitty(session),
        }
    }

    pub fn source(&self) -> &'static str {
        match self.kind {
            TerminalKind::Pty => "pty_render",
            TerminalKind::Kitty => "native_window_capture",
        }
    }

    pub fn pid(&self) -> u32 {
        match &self.inner {
            TerminalInner::Pty(session) => session.pid(),
            TerminalInner::Kitty(session) => session.kitty_pid,
        }
    }

    pub fn size(&self) -> (u16, u16) {
        match &self.inner {
            TerminalInner::Pty(session) => session.size(),
            TerminalInner::Kitty(session) => session.size(),
        }
    }

    pub fn output_seq(&self) -> u64 {
        match &self.inner {
            TerminalInner::Pty(session) => session.output_seq(),
            TerminalInner::Kitty(session) => session.output_seq(),
        }
    }

    pub fn snapshot(&self) -> Option<TerminalSnapshot> {
        match &self.inner {
            TerminalInner::Pty(session) => Some(session.snapshot()),
            TerminalInner::Kitty(_) => None,
        }
    }

    pub fn is_kitty(&self) -> bool {
        self.kind == TerminalKind::Kitty
    }

    /// Capture the current terminal screen as a unified frame (blocking).
    pub fn frame(&self) -> Result<Frame, String> {
        match &self.inner {
            TerminalInner::Pty(session) => {
                if session.is_closed() {
                    return Err("terminal is closed".to_string());
                }
                Ok(session.frame())
            }
            TerminalInner::Kitty(session) => session.screen_frame(),
        }
    }

    /// Capture the current terminal screen without blocking the async
    /// executor. Kitty reads run in a blocking task with a bounded timeout.
    pub async fn frame_async(&self, timeout: Duration) -> Result<Frame, String> {
        match &self.inner {
            TerminalInner::Pty(session) => {
                if session.is_closed() {
                    return Err("terminal is closed".to_string());
                }
                Ok(session.frame())
            }
            TerminalInner::Kitty(session) => session.screen_frame_async(timeout).await,
        }
    }

    /// Capture and publish the current frame into the shared history. When
    /// `force` is false an identical frame reuses the existing reference.
    pub async fn sync_frame(
        &self,
        ui: &Arc<UiRuntime>,
        force: bool,
        timeout: Duration,
    ) -> Result<Arc<Frame>, String> {
        if self.is_exited() {
            ui.mark_source_lost("managed terminal window or process is gone");
            return Err("managed terminal window or process is gone".to_string());
        }
        let frame = self.frame_async(timeout).await?;
        let (published, changed) = ui
            .publish_external(frame, force)
            .map_err(|error| error.message())?;
        let _ = changed;
        Ok(published)
    }

    pub fn observation(&self) -> Result<Value, String> {
        match &self.inner {
            TerminalInner::Pty(session) => {
                if session.is_closed() {
                    return Err("terminal is closed".to_string());
                }
                let mut observation = session.observation();
                if let Some(map) = observation.as_object_mut() {
                    map.insert("source".to_string(), json!("pty"));
                    map.insert("terminal_kind".to_string(), json!("pty"));
                    map.insert("pid".to_string(), json!(session.pid()));
                }
                Ok(observation)
            }
            TerminalInner::Kitty(session) => {
                if session.is_closed() {
                    return Err("terminal is closed".to_string());
                }
                session
                    .observe_text()
                    .map_err(|message| format!("kitty terminal observation failed: {message}"))
            }
        }
    }

    pub async fn resize(
        &self,
        cols: u16,
        rows: u16,
        timeout: std::time::Duration,
    ) -> Result<Value, String> {
        match &self.inner {
            TerminalInner::Pty(session) => {
                let session = Arc::clone(session);
                let _ = timeout;
                tokio::task::spawn_blocking(move || session.resize(cols, rows))
                    .await
                    .map_err(|error| format!("terminal resize task failed: {error}"))?
            }
            TerminalInner::Kitty(session) => session.resize(cols, rows, timeout).await,
        }
    }

    pub fn write_bytes(&self, bytes: &[u8]) -> Result<WriteReport, String> {
        match &self.inner {
            TerminalInner::Pty(session) => Ok(session.write_bytes(bytes)),
            TerminalInner::Kitty(_) => Err(
                "raw byte input is only supported for PTY terminals; use key input for Kitty"
                    .to_string(),
            ),
        }
    }

    pub fn write_keys(&self, keys: &str) -> Result<WriteReport, String> {
        match &self.inner {
            TerminalInner::Pty(session) => session.write_keys(keys),
            TerminalInner::Kitty(session) => session.write_keys(keys),
        }
    }

    pub fn recover(&self, key: &str) -> Result<Value, String> {
        match &self.inner {
            TerminalInner::Pty(session) => session.recover(key),
            TerminalInner::Kitty(session) => session.recover(key),
        }
    }

    pub fn is_exited(&self) -> bool {
        match &self.inner {
            TerminalInner::Pty(session) => session.is_exited(),
            TerminalInner::Kitty(session) => session.is_closed(),
        }
    }

    pub fn try_wait_exit(&self) -> Option<String> {
        match &self.inner {
            TerminalInner::Pty(session) => session.try_wait_exit(),
            TerminalInner::Kitty(session) => {
                if session.is_closed() {
                    Some("kitty terminal closed".to_string())
                } else {
                    None
                }
            }
        }
    }

    pub fn shutdown_blocking(&self) -> TerminalShutdown {
        match &self.inner {
            TerminalInner::Pty(session) => session.shutdown_blocking(),
            TerminalInner::Kitty(session) => {
                session.mark_closed();
                TerminalShutdown {
                    process_reaped: true,
                    reader_stopped: true,
                    notes: Vec::new(),
                }
            }
        }
    }

    /// Simulated PTY image: render the current VT screen with the fixed font
    /// and store the PNG in the owning MCP session.
    pub fn capture_pty(
        &self,
        artifacts: &ArtifactStore,
        owner_id: &str,
        replay_metadata: Option<Value>,
    ) -> Result<CaptureOutcome, ArtifactError> {
        match &self.inner {
            TerminalInner::Pty(session) => {
                let snapshot = session.snapshot();
                let receipt: RenderReceipt = render_snapshot(&snapshot)?;
                let mut warnings = Vec::new();
                if !receipt.missing_glyphs.is_empty() {
                    warnings.push(format!(
                        "missing glyph coverage for {} character(s); visual evidence is not accepted as a pass",
                        receipt.missing_glyphs.len()
                    ));
                }
                let mut metadata = receipt.metadata.clone();
                if let Some(extra) = replay_metadata
                    && let (Some(target), Some(extra)) =
                        (metadata.as_object_mut(), extra.as_object())
                {
                    for (key, value) in extra {
                        target.insert(key.clone(), value.clone());
                    }
                }
                if let Some(map) = metadata.as_object_mut() {
                    map.insert("output_seq".to_string(), json!(session.output_seq()));
                    map.insert(
                        "size".to_string(),
                        json!({ "cols": session.size().0, "rows": session.size().1 }),
                    );
                    map.insert("source".to_string(), json!("pty_render"));
                    map.insert("terminal_kind".to_string(), json!("pty"));
                    map.insert("renderer".to_string(), json!(receipt.renderer));
                }
                let artifact = artifacts.insert(
                    owner_id,
                    "pty_render",
                    receipt.png.clone(),
                    receipt.width,
                    receipt.height,
                    metadata.clone(),
                )?;
                Ok(CaptureOutcome {
                    artifact,
                    receipt_metadata: metadata,
                    warnings,
                })
            }
            TerminalInner::Kitty(session) => {
                capture::capture_kitty_window(session, artifacts, owner_id)
            }
        }
    }
}
