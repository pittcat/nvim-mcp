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

use serde_json::{Value, json};

use super::artifacts::{ArtifactError, ArtifactStore, ImageArtifact};
use pty::{PtySession, TerminalShutdown, WriteReport};
use render::{RenderReceipt, TerminalSnapshot, render_snapshot};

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
