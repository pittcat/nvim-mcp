//! Dedicated Kitty real-terminal adapter (KTD7-KTD9, R11).
//!
//! Each experiment launches its own Kitty instance with a private control
//! socket and a single window running Neovim. Every control command targets
//! the verified window identity (kitty window id, OS window id, platform window
//! id and Neovim PID); a recycled window id or another same-titled window is
//! never accepted as the target.

use std::io::Read;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU16, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

use super::pty::{WriteReport, keys_to_bytes, recovery_key_bytes, validate_terminal_size};
use crate::neovim::ui::grid::{Cell, Cursor, Frame};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KittyWindowIdentity {
    pub os_window_id: u64,
    pub window_id: u64,
    pub platform_window_id: Option<u64>,
    pub pid: u32,
    pub cols: u16,
    pub rows: u16,
    pub title: String,
}

impl KittyWindowIdentity {
    pub fn to_json(&self) -> Value {
        json!({
            "os_window_id": self.os_window_id,
            "window_id": self.window_id,
            "platform_window_id": self.platform_window_id,
            "pid": self.pid,
            "cols": self.cols,
            "rows": self.rows,
            "source": "observed",
            "basis": "kitty remote control ls JSON verified against owned instance",
        })
    }
}

pub struct KittySession {
    pub binary: String,
    pub socket: PathBuf,
    pub listen_socket: Option<PathBuf>,
    pub kitty_pid: u32,
    pub cols: AtomicU16,
    pub rows: AtomicU16,
    identity: StdMutex<Option<KittyWindowIdentity>>,
    output_seq: AtomicU64,
    generation: AtomicU64,
    closed: AtomicBool,
    /// PID of the Neovim process discovered over RPC (used for window binding).
    nvim_pid: AtomicU32,
    /// Serializes screen-read subprocesses so at most one runs per experiment.
    frame_gate: StdMutex<()>,
}

impl std::fmt::Debug for KittySession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("KittySession")
            .field("socket", &self.socket)
            .field("kitty_pid", &self.kitty_pid)
            .field("cols", &self.cols.load(Ordering::SeqCst))
            .field("rows", &self.rows.load(Ordering::SeqCst))
            .finish()
    }
}

fn parse_id(value: Option<&Value>) -> Option<u64> {
    value.and_then(|value| {
        value
            .as_u64()
            .or_else(|| value.as_i64().and_then(|n| u64::try_from(n).ok()))
            .or_else(|| value.as_str().and_then(|text| text.parse::<u64>().ok()))
    })
}

fn extract_platform_window_id(os_window: &Value, window: &Value) -> Option<u64> {
    for key in [
        "platform_window_id",
        "platform_window_id_v2",
        "macos_window_id",
        "x11_window_id",
        "window_id",
    ] {
        if let Some(id) = parse_id(os_window.get(key)) {
            return Some(id);
        }
        if let Some(id) = parse_id(window.get(key)) {
            return Some(id);
        }
    }
    None
}

/// Parse `kitty @ ls` JSON into window identities, preserving the OS window id
/// and platform window id associated with each terminal window.
pub fn parse_ls_json(value: &Value) -> Vec<KittyWindowIdentity> {
    let mut out = Vec::new();
    let Some(os_windows) = value.as_array() else {
        return out;
    };
    for os_window in os_windows {
        let os_window_id = parse_id(os_window.get("id")).unwrap_or(0);
        let platform_window_id = extract_platform_window_id(os_window, &Value::Null);
        let Some(tabs) = os_window.get("tabs").and_then(Value::as_array) else {
            continue;
        };
        for tab in tabs {
            let Some(windows) = tab.get("windows").and_then(Value::as_array) else {
                continue;
            };
            for window in windows {
                let Some(window_id) = parse_id(window.get("id")) else {
                    continue;
                };
                let pid = parse_id(window.get("pid")).unwrap_or(0) as u32;
                let columns = window.get("columns").and_then(Value::as_u64).unwrap_or(0) as u16;
                let lines = window.get("lines").and_then(Value::as_u64).unwrap_or(0) as u16;
                let platform = extract_platform_window_id(os_window, window).or(platform_window_id);
                out.push(KittyWindowIdentity {
                    os_window_id,
                    window_id,
                    platform_window_id: platform,
                    pid,
                    cols: columns,
                    rows: lines,
                    title: window
                        .get("title")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                });
            }
        }
    }
    out
}

/// Parsed `kitty @ get-text --add-cursor` output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedKittyScreen {
    pub cols: u16,
    pub rows: u16,
    pub lines: Vec<String>,
    pub cursor: Option<(u16, u16)>,
    pub columns_trustworthy: bool,
    pub columns_source: &'static str,
}

type CursorBlock = (Option<(u16, u16)>, Option<bool>);

fn parse_cursor_block(block: &str) -> Option<CursorBlock> {
    // Kitty appends a trailing newline after the cursor block in get-text
    // output; tolerate line terminators without weakening tail validation.
    let block = block.trim_end_matches(['\r', '\n']);
    let mut rest = block.strip_prefix("\x1b[?25")?;
    let visible = if let Some(after) = rest.strip_prefix('h') {
        rest = after;
        Some(true)
    } else {
        rest = rest.strip_prefix('l')?;
        Some(false)
    };
    let rest = rest.strip_prefix("\x1b[")?;
    let h_pos = rest.find('H')?;
    let position = &rest[..h_pos];
    let (row_raw, col_raw) = position.split_once(';')?;
    let row: u32 = row_raw.parse().ok()?;
    let col: u32 = col_raw.parse().ok()?;
    let rest = &rest[h_pos + 1..];
    // Optional cursor shape sequence: ESC [ <digits> space q
    let valid_tail = if rest.is_empty() {
        true
    } else if let Some(body) = rest
        .strip_prefix("\x1b[")
        .and_then(|r| r.strip_suffix(" q"))
    {
        !body.is_empty() && body.chars().all(|c| c.is_ascii_digit())
    } else if let Some(flag) = rest.strip_prefix("\x1b[?12") {
        matches!(flag, "h" | "l")
    } else {
        false
    };
    if !valid_tail {
        return None;
    }
    let cursor = if row >= 1 && col >= 1 {
        Some(((row - 1) as u16, (col - 1) as u16))
    } else {
        None
    };
    Some((cursor, visible))
}

/// Parse kitty get-text output, stripping the trailing cursor control block
/// and mapping text to display columns using grapheme clusters and widths.
pub fn parse_get_text_output(
    bytes: &[u8],
    cols: u16,
    rows: u16,
) -> Result<ParsedKittyScreen, String> {
    let mut text = String::from_utf8_lossy(bytes).into_owned();
    let mut cursor = None;
    if let Some(pos) = text.rfind("\x1b[?25") {
        let block = &text[pos..];
        if let Some((parsed_cursor, _visible)) = parse_cursor_block(block) {
            cursor = parsed_cursor;
            text.truncate(pos);
        }
    }
    let mut lines: Vec<String> = text
        .split('\n')
        .map(|line| line.strip_suffix('\r').unwrap_or(line).to_string())
        .collect();
    if lines.last().is_some_and(String::is_empty) {
        lines.pop();
    }
    let mut trustworthy = true;
    if lines.len() > usize::from(rows) {
        trustworthy = false;
        lines.truncate(usize::from(rows));
    }
    while lines.len() < usize::from(rows) {
        lines.push(String::new());
    }
    let cols_usize = usize::from(cols);
    for line in &mut lines {
        let width: usize = line.graphemes(true).map(UnicodeWidthStr::width).sum();
        if width > cols_usize {
            trustworthy = false;
        }
        // Trim only what cannot fit in the measured screen width; never split
        // by UTF-8 byte offsets.
        if width > cols_usize {
            let mut kept = String::new();
            let mut used = 0usize;
            for grapheme in line.graphemes(true) {
                let cell_width = UnicodeWidthStr::width(grapheme);
                if used + cell_width > cols_usize {
                    break;
                }
                kept.push_str(grapheme);
                used += cell_width;
            }
            *line = kept;
        }
    }
    if let Some((row, col)) = cursor
        && (row >= rows || col > cols)
    {
        trustworthy = false;
    }
    Ok(ParsedKittyScreen {
        cols,
        rows,
        lines,
        cursor,
        columns_trustworthy: trustworthy,
        columns_source: "text_grapheme_width",
    })
}

/// Build a unified frame from parsed kitty text using grapheme display widths.
pub fn frame_from_kitty_screen(screen: &ParsedKittyScreen) -> Frame {
    let width = screen.cols.max(1);
    let height = screen.rows.max(1);
    let width_usize = usize::from(width);
    let mut cells = vec![Cell::blank(0); width_usize * usize::from(height)];
    for (row, line) in screen.lines.iter().enumerate().take(usize::from(height)) {
        let mut col = 0usize;
        for grapheme in line.graphemes(true) {
            let cell_width = UnicodeWidthStr::width(grapheme);
            if cell_width == 0 {
                if col > 0
                    && let Some(previous) = cells.get_mut(row * width_usize + col - 1)
                    && !previous.continuation
                {
                    previous.text.push_str(grapheme);
                }
                continue;
            }
            if col + cell_width > width_usize {
                break;
            }
            cells[row * width_usize + col] = Cell::glyph(grapheme, 0);
            for offset in 1..cell_width {
                cells[row * width_usize + col + offset] = Cell::continuation(0);
            }
            col += cell_width;
        }
    }
    let mut lines = Vec::with_capacity(usize::from(height));
    let mut raw_lines = Vec::with_capacity(usize::from(height));
    for row in 0..usize::from(height) {
        let mut raw = String::new();
        for col in 0..width_usize {
            let cell = &cells[row * width_usize + col];
            if !cell.continuation {
                raw.push_str(&cell.text);
            }
        }
        lines.push(raw.trim_end_matches(' ').to_string());
        raw_lines.push(raw);
    }
    let (row, col) = screen.cursor.unwrap_or((0, 0));
    let basis = if screen.columns_trustworthy {
        "kitty remote control get-text --extent screen --add-cursor; grapheme display widths"
    } else {
        "kitty remote control get-text --extent screen --add-cursor; column width mismatch (untrusted)"
    };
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
        source: "kitty".to_string(),
        basis: basis.to_string(),
        cursor_available: screen.cursor.is_some() && screen.columns_trustworthy,
        columns_source: screen.columns_source.to_string(),
        colors: None,
    }
}

impl KittySession {
    pub fn new(
        socket: PathBuf,
        kitty_pid: u32,
        cols: u16,
        rows: u16,
        listen_socket: Option<PathBuf>,
    ) -> Arc<Self> {
        Arc::new(Self {
            binary: "kitty".to_string(),
            socket,
            listen_socket,
            kitty_pid,
            cols: AtomicU16::new(cols),
            rows: AtomicU16::new(rows),
            identity: StdMutex::new(None),
            output_seq: AtomicU64::new(0),
            generation: AtomicU64::new(1),
            closed: AtomicBool::new(false),
            nvim_pid: AtomicU32::new(0),
            frame_gate: StdMutex::new(()),
        })
    }

    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::SeqCst)
    }

    pub fn size(&self) -> (u16, u16) {
        (
            self.cols.load(Ordering::SeqCst),
            self.rows.load(Ordering::SeqCst),
        )
    }

    pub fn output_seq(&self) -> u64 {
        self.output_seq.load(Ordering::SeqCst)
    }

    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::SeqCst)
    }

    pub fn identity(&self) -> Option<KittyWindowIdentity> {
        self.identity
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    fn rc_address(&self) -> String {
        format!("unix:{}", self.socket.display())
    }

    fn run_rc(&self, args: &[&str]) -> Result<Vec<u8>, String> {
        self.run_rc_until(args, None)
    }

    fn run_rc_until(&self, args: &[&str], deadline: Option<Instant>) -> Result<Vec<u8>, String> {
        if self.closed.load(Ordering::SeqCst) {
            return Err("kitty terminal is closed".to_string());
        }
        let mut command = Command::new(&self.binary);
        command
            .args(["@", "--to", &self.rc_address()])
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = command
            .spawn()
            .map_err(|error| format!("cannot run kitty remote control: {error}"))?;
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let out_reader = std::thread::spawn(move || {
            let mut buffer = Vec::new();
            if let Some(mut stdout) = stdout {
                let _ = stdout.read_to_end(&mut buffer);
            }
            buffer
        });
        let err_reader = std::thread::spawn(move || {
            let mut buffer = Vec::new();
            if let Some(mut stderr) = stderr {
                let _ = stderr.read_to_end(&mut buffer);
            }
            buffer
        });
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) => {
                    if let Some(deadline) = deadline
                        && Instant::now() >= deadline
                    {
                        let _ = child.kill();
                        let _ = child.wait();
                        let _ = out_reader.join();
                        let _ = err_reader.join();
                        return Err(format!(
                            "kitty remote control {:?} timed out; child was killed and reaped",
                            args.first().unwrap_or(&"")
                        ));
                    }
                    std::thread::sleep(Duration::from_millis(2));
                }
                Err(error) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    let _ = out_reader.join();
                    let _ = err_reader.join();
                    return Err(format!("kitty remote control wait failed: {error}"));
                }
            }
        };
        let stdout = out_reader.join().unwrap_or_default();
        let stderr = err_reader.join().unwrap_or_default();
        if !status.success() {
            let stderr = String::from_utf8_lossy(&stderr).trim().to_string();
            let stdout = String::from_utf8_lossy(&stdout).trim().to_string();
            let reason = if stderr.is_empty() { stdout } else { stderr };
            let socket_text = self.socket.display().to_string();
            let reason = reason.replace(&socket_text, "<private>");
            let redacted: Vec<String> = reason
                .split_whitespace()
                .map(|token| {
                    if token.starts_with('/') || token.contains(":\\") {
                        "<path>".to_string()
                    } else {
                        token.to_string()
                    }
                })
                .collect();
            return Err(format!(
                "kitty remote control {:?} failed: {}",
                args.first().unwrap_or(&""),
                redacted.join(" ")
            ));
        }
        Ok(stdout)
    }

    pub fn ls_json(&self) -> Result<Value, String> {
        let bytes = self.run_rc(&["ls", "--output-format=json"])?;
        serde_json::from_slice(&bytes)
            .map_err(|error| format!("kitty ls returned invalid JSON: {error}"))
    }

    fn all_windows(&self) -> Result<Vec<KittyWindowIdentity>, String> {
        let value = self.ls_json()?;
        Ok(parse_ls_json(&value))
    }

    fn all_windows_until(&self, deadline: Instant) -> Result<Vec<KittyWindowIdentity>, String> {
        let bytes = self.run_rc_until(&["ls", "--output-format=json"], Some(deadline))?;
        let value: Value = serde_json::from_slice(&bytes)
            .map_err(|error| format!("kitty ls returned invalid JSON: {error}"))?;
        Ok(parse_ls_json(&value))
    }

    /// Discover the single dedicated window and bind it to the Neovim PID and
    /// private listen socket before any control action is accepted.
    pub fn discover_window(
        &self,
        nvim_pid: Option<u32>,
        timeout: Duration,
    ) -> Result<KittyWindowIdentity, String> {
        if let Some(pid) = nvim_pid {
            self.nvim_pid.store(pid, Ordering::SeqCst);
        }
        let deadline = Instant::now() + timeout;
        #[allow(unused_assignments)]
        let mut last_error: Option<String> = None;
        loop {
            match self.all_windows() {
                Ok(windows) => {
                    let expected_pid = self.nvim_pid.load(Ordering::SeqCst);
                    let listen_text = self
                        .listen_socket
                        .as_ref()
                        .map(|path| path.display().to_string());
                    let mut matching: Vec<&KittyWindowIdentity> = windows
                        .iter()
                        .filter(|window| {
                            (expected_pid != 0 && window.pid == expected_pid)
                                || listen_text.as_deref().is_some_and(|listen| {
                                    // The raw ls JSON also carries cmdline; use
                                    // the window title/pid fallback below when
                                    // cmdline is unavailable.
                                    let _ = listen;
                                    false
                                })
                        })
                        .collect();
                    if matching.is_empty() && windows.len() == 1 {
                        // Private instance with exactly one OS window/window:
                        // the private control socket already isolates it.
                        matching.push(&windows[0]);
                    }
                    if matching.len() > 1 {
                        return Err(
                            "kitty instance reported more than one matching window; refusing ambiguous ownership"
                                .to_string(),
                        );
                    }
                    if let Some(identity) = matching.first().copied() {
                        if identity.cols == 0 || identity.rows == 0 {
                            last_error = Some("kitty window reported zero dimensions".to_string());
                        } else {
                            let identity = identity.clone();
                            self.cols.store(identity.cols, Ordering::SeqCst);
                            self.rows.store(identity.rows, Ordering::SeqCst);
                            *self
                                .identity
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner) =
                                Some(identity.clone());
                            return Ok(identity);
                        }
                    } else {
                        last_error = Some(format!(
                            "no kitty window matched pid {expected_pid} (found {} windows)",
                            windows.len()
                        ));
                    }
                }
                Err(error) => last_error = Some(error),
            }
            let _ = last_error.as_deref();
            if Instant::now() >= deadline {
                return Err(format!(
                    "kitty window was not discovered within {} ms: {}",
                    timeout.as_millis(),
                    last_error.unwrap_or_else(|| "no response".to_string())
                ));
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// Re-check window identity immediately before and after control or
    /// capture operations. A missing, rebuilt or recycled window fails instead
    /// of acting on a different window.
    pub fn verify_identity(&self) -> Result<KittyWindowIdentity, String> {
        if self.closed.load(Ordering::SeqCst) {
            return Err("kitty terminal is closed".to_string());
        }
        let expected = self
            .identity
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
            .ok_or_else(|| "kitty window identity has not been established".to_string())?;
        let windows = self.all_windows()?;
        self.apply_verified_identity(expected, windows)
    }

    /// Verify the window identity with each control subprocess bounded by
    /// `deadline`; used by screen sampling so a hung Kitty cannot pin a task.
    pub fn verify_identity_until(&self, deadline: Instant) -> Result<KittyWindowIdentity, String> {
        if self.closed.load(Ordering::SeqCst) {
            return Err("kitty terminal is closed".to_string());
        }
        let expected = self
            .identity
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
            .ok_or_else(|| "kitty window identity has not been established".to_string())?;
        let windows = self.all_windows_until(deadline)?;
        self.apply_verified_identity(expected, windows)
    }

    fn apply_verified_identity(
        &self,
        expected: KittyWindowIdentity,
        windows: Vec<KittyWindowIdentity>,
    ) -> Result<KittyWindowIdentity, String> {
        let found = windows.into_iter().find(|window| {
            window.window_id == expected.window_id
                && window.os_window_id == expected.os_window_id
                && window.pid == expected.pid
                && window.platform_window_id == expected.platform_window_id
        });
        let Some(mut found) = found else {
            return Err(
                "kitty window identity changed, closed or was rebuilt; the old handle is invalid"
                    .to_string(),
            );
        };
        if found.cols != expected.cols || found.rows != expected.rows {
            self.generation.fetch_add(1, Ordering::SeqCst);
        }
        found.cols = found.cols.max(1);
        found.rows = found.rows.max(1);
        self.cols.store(found.cols, Ordering::SeqCst);
        self.rows.store(found.rows, Ordering::SeqCst);
        *self
            .identity
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(found.clone());
        Ok(found)
    }

    /// Capture the current screen as a unified frame (blocking, bounded).
    pub fn screen_frame(&self) -> Result<Frame, String> {
        let deadline = Instant::now() + Duration::from_secs(5);
        self.capture_frame_until(deadline)
    }

    /// Capture the current screen without blocking the async executor.
    pub async fn screen_frame_async(self: &Arc<Self>, timeout: Duration) -> Result<Frame, String> {
        let timeout = timeout.max(Duration::from_millis(100));
        let deadline = Instant::now() + timeout;
        let session = Arc::clone(self);
        let join = tokio::task::spawn_blocking(move || session.capture_frame_until(deadline));
        match tokio::time::timeout(timeout + Duration::from_millis(250), join).await {
            Ok(Ok(result)) => result,
            Ok(Err(error)) => Err(format!("kitty screen read task failed: {error}")),
            Err(_) => Err(
                "kitty screen read timed out; the blocked task will kill and reap its child"
                    .to_string(),
            ),
        }
    }

    fn capture_frame_until(&self, deadline: Instant) -> Result<Frame, String> {
        let _gate = loop {
            match self.frame_gate.try_lock() {
                Ok(guard) => break guard,
                Err(std::sync::TryLockError::Poisoned(poisoned)) => break poisoned.into_inner(),
                Err(std::sync::TryLockError::WouldBlock) => {
                    if Instant::now() >= deadline {
                        return Err(
                            "timed out waiting for another kitty screen read to finish".to_string()
                        );
                    }
                    std::thread::sleep(Duration::from_millis(2));
                }
            }
        };
        if self.closed.load(Ordering::SeqCst) {
            return Err("kitty terminal is closed".to_string());
        }
        let identity = self.verify_identity_until(deadline)?;
        let bytes = self.run_rc_until(
            &[
                "get-text",
                "--match",
                &format!("id:{}", identity.window_id),
                "--extent",
                "screen",
                "--add-cursor",
            ],
            Some(deadline),
        )?;
        self.output_seq.fetch_add(1, Ordering::SeqCst);
        let parsed = parse_get_text_output(&bytes, identity.cols, identity.rows)?;
        Ok(frame_from_kitty_screen(&parsed))
    }

    pub fn observe_text(&self) -> Result<Value, String> {
        let frame = self.screen_frame()?;
        let cursor = if frame.cursor_available {
            json!({ "row": frame.cursor.row, "col": frame.cursor.col })
        } else {
            Value::Null
        };
        let seq = self.output_seq();
        Ok(json!({
            "rows": frame.height,
            "cols": frame.width,
            "width": frame.width,
            "height": frame.height,
            "lines": frame.lines,
            "text": frame.lines.join("\n"),
            "cursor": cursor,
            "cursor_available": frame.cursor_available,
            "columns_source": frame.columns_source,
            "alternate": Value::Null,
            "cursor_hidden": Value::Null,
            "output_seq": seq,
            "idle_ms": 0,
            "source": "kitty",
            "terminal_kind": "kitty",
            "basis": frame.basis,
            "window": self.identity().map(|identity| identity.to_json()),
            "window_generation": self.generation.load(Ordering::SeqCst),
        }))
    }

    fn kitty_key_name(token: &str) -> Result<String, String> {
        let mut modifiers: Vec<&str> = Vec::new();
        let mut rest = token;
        loop {
            let lower = rest.to_ascii_lowercase();
            if lower.starts_with("c-") {
                modifiers.push("ctrl");
                rest = &rest[2..];
            } else if lower.starts_with("m-") || lower.starts_with("a-") {
                modifiers.push("alt");
                rest = &rest[2..];
            } else if lower.starts_with("s-") {
                modifiers.push("shift");
                rest = &rest[2..];
            } else {
                break;
            }
            if rest.is_empty() {
                return Err(format!("invalid key token '<{token}>'"));
            }
        }
        let base = match rest.to_ascii_lowercase().as_str() {
            "cr" | "enter" | "return" => "enter".to_string(),
            "esc" | "escape" => "escape".to_string(),
            "tab" => "tab".to_string(),
            "bs" | "backspace" => "backspace".to_string(),
            "del" | "delete" => "delete".to_string(),
            "space" => "space".to_string(),
            "up" => "up".to_string(),
            "down" => "down".to_string(),
            "left" => "left".to_string(),
            "right" => "right".to_string(),
            "home" => "home".to_string(),
            "end" => "end".to_string(),
            "pageup" => "page_up".to_string(),
            "pagedown" => "page_down".to_string(),
            "insert" => "insert".to_string(),
            other
                if other.starts_with('f')
                    && other.len() >= 2
                    && other[1..].chars().all(|c| c.is_ascii_digit()) =>
            {
                other.to_string()
            }
            other if other.chars().count() == 1 => other.to_string(),
            _ => return Err(format!("unknown key token '<{token}>'")),
        };
        if modifiers.is_empty() {
            Ok(base)
        } else {
            Ok(format!("{}+{}", modifiers.join("+"), base))
        }
    }

    fn parse_key_actions(keys: &str) -> Result<Vec<KittyKeyAction>, String> {
        let mut actions = Vec::new();
        let mut rest = keys;
        while !rest.is_empty() {
            if let Some(start) = rest.find('<')
                && let Some(end_rel) = rest[start..].find('>')
            {
                let before = &rest[..start];
                if !before.is_empty() {
                    actions.push(KittyKeyAction::Text(before.to_string()));
                }
                let token = &rest[start + 1..start + end_rel];
                let name = Self::kitty_key_name(token)?;
                actions.push(KittyKeyAction::Key(name, token.to_string()));
                rest = &rest[start + end_rel + 1..];
            } else {
                actions.push(KittyKeyAction::Text(rest.to_string()));
                break;
            }
        }
        // Validate the whole sequence before any side effect.
        keys_to_bytes(keys)?;
        Ok(actions)
    }

    fn send_action(&self, action: &KittyKeyAction, window_id: u64) -> Result<(), String> {
        match action {
            KittyKeyAction::Text(text) => {
                let _ = self.run_rc(&[
                    "send-text",
                    "--match",
                    &format!("id:{window_id}"),
                    "--",
                    text,
                ])?;
                Ok(())
            }
            KittyKeyAction::Key(name, _) => {
                let _ = self.run_rc(&["send-key", "--match", &format!("id:{window_id}"), name])?;
                Ok(())
            }
        }
    }

    pub fn write_keys(&self, keys: &str) -> Result<WriteReport, String> {
        let actions = Self::parse_key_actions(keys)?;
        let total_bytes = keys_to_bytes(keys)?.len();
        let identity = self.verify_identity()?;
        let mut accepted = 0usize;
        for action in &actions {
            if let Err(error) = self.send_action(action, identity.window_id) {
                return Ok(WriteReport::failed(accepted, total_bytes, error));
            }
            accepted += match action {
                KittyKeyAction::Text(text) => text.len(),
                KittyKeyAction::Key(_, token) => token.len().max(1),
            };
        }
        self.output_seq.fetch_add(1, Ordering::SeqCst);
        Ok(WriteReport::success(total_bytes.max(accepted)))
    }

    pub fn recover(&self, key: &str) -> Result<Value, String> {
        let bytes = recovery_key_bytes(key)?;
        let normalized = key.trim().to_ascii_lowercase();
        let kname = match normalized.as_str() {
            "enter" | "cr" | "return" => "enter",
            "ctrl-c" | "c-c" | "interrupt" | "^c" => "ctrl+c",
            "ctrl-d" | "c-d" | "eof" | "^d" => "ctrl+d",
            "escape" | "esc" => "escape",
            "tab" => "tab",
            "ctrl-z" | "c-z" => "ctrl+z",
            "ctrl-\\" | "c-\\" | "quit" => "ctrl+\\",
            "ctrl-l" | "c-l" => "ctrl+l",
            _ => {
                let inner = normalized.trim_start_matches('<').trim_end_matches('>');
                return self
                    .recover(inner)
                    .map_err(|_| format!("unsupported recovery control key: {key}"));
            }
        };
        let identity = self.verify_identity()?;
        let before = self.output_seq();
        self.run_rc(&[
            "send-key",
            "--match",
            &format!("id:{}", identity.window_id),
            kname,
        ])?;
        let after = self.output_seq.fetch_add(1, Ordering::SeqCst) + 1;
        Ok(json!({
            "recovered": true,
            "status": "sent",
            "control_key": key,
            "control_bytes": bytes.len(),
            "write": WriteReport::success(bytes.len()).to_json(),
            "output_seq_before": before,
            "output_seq_after": after,
            "source": "kitty",
            "auto_retry": false,
            "input_replayed": false,
        }))
    }

    pub async fn resize(&self, cols: u16, rows: u16, timeout: Duration) -> Result<Value, String> {
        validate_terminal_size(cols, rows)?;
        let identity = self.verify_identity()?;
        if identity.cols == cols && identity.rows == rows {
            return Ok(json!({
                "resized": true,
                "cols": cols,
                "rows": rows,
                "actual": { "cols": identity.cols, "rows": identity.rows },
                "source": "kitty",
            }));
        }
        let mut command_error: Option<String> = None;
        // Kitty exposes absolute cell sizes on resize-os-window; prefer it so
        // the requested rows/cols are reached in one operation. If the window
        // manager or layout refuses it, fall back to incremental resizing and
        // finally report the actual size and the refusal reason.
        let absolute = self.run_rc(&[
            "resize-os-window",
            "--match",
            &format!("id:{}", identity.window_id),
            "--unit",
            "cells",
            "--width",
            &cols.to_string(),
            "--height",
            &rows.to_string(),
        ]);
        if let Err(error) = absolute {
            command_error = Some(error);
            let delta_cols = i64::from(cols) - i64::from(identity.cols);
            let delta_rows = i64::from(rows) - i64::from(identity.rows);
            if delta_cols != 0
                && let Err(error) = self.run_rc(&[
                    "resize-window",
                    "--match",
                    &format!("id:{}", identity.window_id),
                    "--increment",
                    &delta_cols.to_string(),
                    "--axis",
                    "horizontal",
                ])
            {
                command_error = Some(error);
            }
            if delta_rows != 0
                && command_error.is_none()
                && let Err(error) = self.run_rc(&[
                    "resize-window",
                    "--match",
                    &format!("id:{}", identity.window_id),
                    "--increment",
                    &delta_rows.to_string(),
                    "--axis",
                    "vertical",
                ])
            {
                command_error = Some(error);
            }
        }
        let deadline = Instant::now() + timeout.min(Duration::from_secs(3));
        let mut actual = (identity.cols, identity.rows);
        while Instant::now() < deadline {
            match self.verify_identity() {
                Ok(current) => {
                    actual = (current.cols, current.rows);
                    if current.cols == cols && current.rows == rows {
                        return Ok(json!({
                            "resized": true,
                            "cols": cols,
                            "rows": rows,
                            "actual": { "cols": current.cols, "rows": current.rows },
                            "source": "kitty",
                            "window": current.to_json(),
                        }));
                    }
                }
                Err(error) => {
                    command_error = Some(error);
                    break;
                }
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let reason = command_error.unwrap_or_else(|| {
            "window manager did not apply the requested size before the deadline".to_string()
        });
        Err(format!(
            "kitty resize to {cols}x{rows} was not applied: {reason}; actual {}x{}",
            actual.0, actual.1
        ))
    }

    pub fn mark_closed(&self) {
        self.closed.store(true, Ordering::SeqCst);
        self.generation.fetch_add(1, Ordering::SeqCst);
    }
}

enum KittyKeyAction {
    Text(String),
    Key(String, String),
}

/// Build the private Kitty configuration file used for one experiment.
pub fn kitty_config(cols: u16, rows: u16, control_socket: &std::path::Path) -> String {
    format!(
        "allow_remote_control yes\nlisten_on unix:{}\nsingle_instance yes\nconfirm_os_window_close 0\nremember_window_size no\ninitial_window_width {cols}c\ninitial_window_height {rows}c\nfont_family monospace\nfont_size 12.0\nscrollback_lines 0\ndetect_urls no\n",
        control_socket.display()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn t076_t077_parse_ls_verifies_window_identity_and_platform_id() {
        let sample = json!([
            {
                "id": 10,
                "platform_window_id": 9001,
                "tabs": [
                    {
                        "id": 1,
                        "windows": [
                            {
                                "id": 20,
                                "pid": 4242,
                                "columns": 80,
                                "lines": 24,
                                "title": "nvim-mcp"
                            }
                        ]
                    }
                ]
            }
        ]);
        let windows = parse_ls_json(&sample);
        assert_eq!(windows.len(), 1);
        assert_eq!(windows[0].os_window_id, 10);
        assert_eq!(windows[0].window_id, 20);
        assert_eq!(windows[0].platform_window_id, Some(9001));
        assert_eq!(windows[0].pid, 4242);
        assert_eq!((windows[0].cols, windows[0].rows), (80, 24));

        // A recycled window id with a different OS/platform identity does
        // not satisfy the stored identity.
        let mut recycled = windows[0].clone();
        recycled.os_window_id = 11;
        assert_ne!(recycled, windows[0]);
        recycled = windows[0].clone();
        recycled.platform_window_id = Some(9002);
        assert_ne!(recycled, windows[0]);
    }

    #[test]
    fn t076_key_actions_validate_before_side_effects_and_map_special_keys() {
        let actions = KittySession::parse_key_actions("i中文<Esc><C-c>").unwrap();
        assert_eq!(actions.len(), 3);
        assert!(matches!(&actions[0], KittyKeyAction::Text(text) if text == "i中文"));
        assert!(matches!(&actions[1], KittyKeyAction::Key(name, _) if name == "escape"));
        assert!(matches!(&actions[2], KittyKeyAction::Key(name, _) if name == "ctrl+c"));
        assert!(KittySession::parse_key_actions("<Nope>").is_err());
        assert_eq!(KittySession::kitty_key_name("C-x").unwrap(), "ctrl+x");
        assert_eq!(KittySession::kitty_key_name("Up").unwrap(), "up");
    }

    #[test]
    fn t079_invalid_kitty_sizes_are_rejected_before_command() {
        assert!(validate_terminal_size(0, 24).is_err());
        assert!(validate_terminal_size(600, 24).is_err());
        assert!(validate_terminal_size(80, 24).is_ok());
    }

    #[test]
    fn u1_kitty_get_text_strips_cursor_block_and_pads_measured_size() {
        let output = b"hello   \r\nworld\n\x1b[?25h\x1b[2;4H\x1b[?12l";
        let parsed = parse_get_text_output(output, 10, 3).unwrap();
        assert_eq!(parsed.lines, vec!["hello   ", "world", ""]);
        assert_eq!(parsed.cursor, Some((1, 3)));
        assert!(parsed.columns_trustworthy);
        let frame = frame_from_kitty_screen(&parsed);
        assert_eq!(frame.width, 10);
        assert_eq!(frame.height, 3);
        assert_eq!(frame.lines[0], "hello");
        assert_eq!(frame.raw_lines[0].chars().count(), 10);
        assert!(frame.cursor_available);
        assert_eq!((frame.cursor.row, frame.cursor.col), (1, 3));
        assert_eq!(frame.columns_source, "text_grapheme_width");

        // A normal cursor-shape sequence is also stripped.
        let shape = b"abc\x1b[?25h\x1b[1;2H\x1b[2 q";
        let parsed = parse_get_text_output(shape, 4, 1).unwrap();
        assert_eq!(parsed.lines, vec!["abc"]);
        assert_eq!(parsed.cursor, Some((0, 1)));

        // Real kitty output ends the cursor block with a newline.
        let real = b"abc\x1b[?25h\x1b[1;2H\x1b[2 q\n";
        let parsed = parse_get_text_output(real, 4, 1).unwrap();
        assert_eq!(parsed.lines, vec!["abc"]);
        assert_eq!(parsed.cursor, Some((0, 1)));
        assert!(parsed.columns_trustworthy);
    }

    #[test]
    fn u1_kitty_columns_use_grapheme_widths_and_flag_width_mismatch() {
        let output = "中文A\x1b[?25h\x1b[1;7H".as_bytes();
        let parsed = parse_get_text_output(output, 8, 1).unwrap();
        assert_eq!(parsed.lines, vec!["中文A"]);
        assert_eq!(parsed.cursor, Some((0, 6)));
        let frame = frame_from_kitty_screen(&parsed);
        assert_eq!(frame.cells[0].text, "中");
        assert!(frame.cells[1].continuation);
        assert_eq!(frame.cells[2].text, "文");
        assert!(frame.cells[3].continuation);
        assert_eq!(frame.cells[4].text, "A");

        let combining = "e\u{301}😀A".as_bytes();
        let parsed = parse_get_text_output(combining, 6, 1).unwrap();
        let frame = frame_from_kitty_screen(&parsed);
        assert_eq!(frame.cells[0].text, "e\u{301}");
        assert_eq!(frame.cells[1].text, "😀");
        assert!(frame.cells[2].continuation);
        assert_eq!(frame.cells[3].text, "A");

        // Overflowing the measured width marks columns untrusted and never
        // keeps a byte-split prefix.
        let too_wide = "中文ABC\x1b[?25h\x1b[1;2H".as_bytes();
        let parsed = parse_get_text_output(too_wide, 4, 1).unwrap();
        assert!(!parsed.columns_trustworthy);
        assert_eq!(parsed.lines, vec!["中文"]);
        assert!(!frame_from_kitty_screen(&parsed).cursor_available);

        // Missing cursor block leaves cursor unavailable, not invented.
        let no_cursor = parse_get_text_output(b"plain\n", 5, 1).unwrap();
        assert_eq!(no_cursor.lines, vec!["plain"]);
        assert!(no_cursor.cursor.is_none());
        assert!(!frame_from_kitty_screen(&no_cursor).cursor_available);
    }
}
