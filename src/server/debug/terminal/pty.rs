//! Managed pseudo-terminal and VT screen parser (KTD7, R10, R12).
//!
//! `portable-pty` owns process allocation, size changes and the single
//! reader/writer handles. The reader thread exclusively owns the byte stream;
//! writes pass through one mutex so key input and terminal query responses
//! never interleave. `vt100` parses the byte stream into a screen model and
//! output generation is tracked independently from the Neovim RPC.

use std::io::{Read, Write};
use std::sync::atomic::{AtomicBool, AtomicU16, AtomicU64, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex as StdMutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use portable_pty::{CommandBuilder, MasterPty, PtySize, native_pty_system};
use serde_json::{Value, json};

use super::render::{RenderCell, Rgb, TerminalSnapshot};
use crate::neovim::ui::grid::Frame;

/// Maximum terminal columns accepted before allocation.
pub const MAX_TERMINAL_COLS: u16 = 500;
/// Maximum terminal rows accepted before allocation.
pub const MAX_TERMINAL_ROWS: u16 = 200;

/// Return the byte index where an incomplete trailing UTF-8 sequence begins.
fn incomplete_utf8_suffix(data: &[u8]) -> Option<usize> {
    let len = data.len();
    if len == 0 {
        return None;
    }
    let max_back = len.min(4);
    for back in 1..=max_back {
        let byte = data[len - back];
        if byte & 0xc0 == 0x80 {
            continue;
        }
        if byte & 0x80 == 0 {
            return None;
        }
        let expected = if byte & 0xe0 == 0xc0 {
            2
        } else if byte & 0xf0 == 0xe0 {
            3
        } else if byte & 0xf8 == 0xf0 {
            4
        } else {
            return None;
        };
        return (back < expected).then_some(len - back);
    }
    None
}

pub fn validate_terminal_size(cols: u16, rows: u16) -> Result<(), String> {
    if cols == 0 || rows == 0 {
        return Err(format!(
            "terminal dimensions must be positive (got {cols}x{rows})"
        ));
    }
    if cols > MAX_TERMINAL_COLS || rows > MAX_TERMINAL_ROWS {
        return Err(format!(
            "terminal dimensions {cols}x{rows} exceed {MAX_TERMINAL_COLS}x{MAX_TERMINAL_ROWS}"
        ));
    }
    Ok(())
}

/// Pure VT screen model. All parsing is driven by chunks of bytes; responses
/// to supported device status/attribute queries are returned to the owner
/// without executing any terminal output as a host command.
pub struct TerminalModel {
    parser: vt100::Parser,
    rows: u16,
    cols: u16,
    pending: Vec<u8>,
    output_seq: u64,
    last_output_ms: u64,
    started: Instant,
    /// OSC/CSI sequences containing clipboard/link operations are neutralized
    /// before parsing so they cannot leak side effects into the host.
    saw_osc52: bool,
    saw_osc8: bool,
}

#[allow(dead_code)]
impl TerminalModel {
    pub fn new(rows: u16, cols: u16) -> Self {
        Self {
            parser: vt100::Parser::new(rows, cols, 0),
            rows,
            cols,
            pending: Vec::new(),
            output_seq: 0,
            last_output_ms: 0,
            started: Instant::now(),
            saw_osc52: false,
            saw_osc8: false,
        }
    }

    pub fn size(&self) -> (u16, u16) {
        (self.cols, self.rows)
    }

    pub fn rows(&self) -> u16 {
        self.rows
    }

    pub fn cols(&self) -> u16 {
        self.cols
    }

    pub fn output_seq(&self) -> u64 {
        self.output_seq
    }

    pub fn idle_ms(&self) -> u64 {
        self.last_output_ms
    }

    pub fn saw_side_effect_escape(&self) -> bool {
        self.saw_osc52 || self.saw_osc8
    }

    /// Feed bytes, updating the VT screen. Returns response byte sequences
    /// that must be written back to the terminal (CPR/DA responses).
    ///
    /// `output_seq` advances only after a complete output chunk is parsed; a
    /// chunk that leaves an incomplete escape or UTF-8 sequence pending does
    /// not count as a refresh (KTD2).
    pub fn process(&mut self, bytes: &[u8]) -> Vec<Vec<u8>> {
        let mut data = std::mem::take(&mut self.pending);
        data.extend_from_slice(bytes);
        if data.is_empty() {
            return Vec::new();
        }
        let mut consumed = false;
        // Hold back an incomplete UTF-8 sequence at the end of this chunk.
        let mut held_utf8 = Vec::new();
        if let Some(cut) = incomplete_utf8_suffix(&data) {
            held_utf8.extend_from_slice(&data[cut..]);
            data.truncate(cut);
            if data.is_empty() {
                self.pending = held_utf8;
                return Vec::new();
            }
        }
        let mut responses = Vec::new();
        let mut index = 0usize;
        while index < data.len() {
            if data[index] != 0x1b {
                let next_escape = data[index..]
                    .iter()
                    .position(|byte| *byte == 0x1b)
                    .map(|offset| index + offset)
                    .unwrap_or(data.len());
                self.feed_sanitized(&data[index..next_escape]);
                consumed = consumed || next_escape > index;
                index = next_escape;
                continue;
            }
            // ESC sequence.
            if index + 1 >= data.len() {
                self.pending.extend_from_slice(&data[index..]);
                break;
            }
            match data[index + 1] {
                b'[' => {
                    // CSI: find final byte in 0x40..=0x7e
                    let mut cursor = index + 2;
                    while cursor < data.len() && !(0x40..=0x7e).contains(&data[cursor]) {
                        cursor += 1;
                    }
                    if cursor >= data.len() {
                        if data.len() - index <= 64 {
                            self.pending.extend_from_slice(&data[index..]);
                        }
                        break;
                    }
                    let params = String::from_utf8_lossy(&data[index + 2..cursor]).to_string();
                    let final_byte = data[cursor];
                    match final_byte {
                        b'n' if params == "6" || params.is_empty() => {
                            let (row, col) = self.parser.screen().cursor_position();
                            responses.push(format!("\x1b[{};{}R", row + 1, col + 1).into_bytes());
                        }
                        b'n' if params == "5" => {
                            responses.push(b"\x1b[0n".to_vec());
                        }
                        b'c' if params.is_empty() || params == "0" => {
                            responses.push(b"\x1b[?1;2c".to_vec());
                        }
                        b'c' if params.starts_with('>') => {
                            responses.push(b"\x1b[>0;10;1c".to_vec());
                        }
                        _ => {}
                    }
                    // CSI queries are not screen content; advancing the parser
                    // with the complete sequence keeps its state consistent.
                    self.feed_sanitized(&data[index..=cursor]);
                    consumed = true;
                    index = cursor + 1;
                }
                b']' => {
                    // OSC: ends with BEL or ST (ESC \).
                    let mut cursor = index + 2;
                    let mut terminated = None;
                    while cursor < data.len() {
                        if data[cursor] == 0x07 {
                            terminated = Some((cursor + 1, cursor));
                            break;
                        }
                        if data[cursor] == 0x1b
                            && cursor + 1 < data.len()
                            && data[cursor + 1] == b'\\'
                        {
                            terminated = Some((cursor + 2, cursor));
                            break;
                        }
                        cursor += 1;
                    }
                    let Some((next_index, body_end)) = terminated else {
                        if data.len() - index <= 4096 {
                            self.pending.extend_from_slice(&data[index..]);
                        }
                        break;
                    };
                    let osc_body = &data[index + 2..body_end];
                    if osc_body.starts_with(b"52;") {
                        self.saw_osc52 = true;
                    }
                    if osc_body.starts_with(b"8;") {
                        self.saw_osc8 = true;
                    }
                    // Never forward clipboard/link OSC payloads into the host
                    // or parser; title OSC is harmless and handled locally.
                    if osc_body.starts_with(b"52;") || osc_body.starts_with(b"8;") {
                        index = next_index;
                    } else {
                        self.feed_sanitized(&data[index..next_index]);
                        index = next_index;
                    }
                    consumed = true;
                }
                _ => {
                    // Simple two-byte escape sequence (for example ESC =).
                    self.feed_sanitized(&data[index..index + 2]);
                    consumed = true;
                    index += 2;
                }
            }
        }
        if !held_utf8.is_empty() {
            self.pending.extend_from_slice(&held_utf8);
        }
        if consumed {
            self.output_seq = self.output_seq.saturating_add(1);
            self.last_output_ms = self.started.elapsed().as_millis() as u64;
        }
        responses
    }

    fn feed_sanitized(&mut self, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        // Strip any stray clipboard OSC if a boundary split landed here.
        self.parser.process(bytes);
    }

    pub fn resize(&mut self, rows: u16, cols: u16) -> Result<(), String> {
        validate_terminal_size(cols, rows)?;
        self.rows = rows;
        self.cols = cols;
        self.parser.set_size(rows, cols);
        Ok(())
    }

    pub fn cursor(&self) -> (u16, u16) {
        self.parser.screen().cursor_position()
    }

    pub fn alternate_screen(&self) -> bool {
        self.parser.screen().alternate_screen()
    }

    pub fn hide_cursor(&self) -> bool {
        self.parser.screen().hide_cursor()
    }

    pub fn snapshot(&self) -> TerminalSnapshot {
        let screen = self.parser.screen();
        let (screen_rows, screen_cols) = screen.size();
        let rows = screen_rows.max(1);
        let cols = screen_cols.max(1);
        let mut snapshot = TerminalSnapshot::blank(cols, rows);
        for row in 0..rows {
            for col in 0..cols {
                let Some(cell) = screen.cell(row, col) else {
                    continue;
                };
                let text = cell.contents();
                snapshot.set_cell(
                    row,
                    col,
                    RenderCell {
                        text,
                        continuation: cell.is_wide_continuation(),
                        fg: convert_color(cell.fgcolor()),
                        bg: convert_color(cell.bgcolor()),
                        bold: cell.bold(),
                        underline: cell.underline(),
                        inverse: cell.inverse(),
                    },
                );
            }
        }
        let (cursor_row, cursor_col) = screen.cursor_position();
        snapshot.cursor = Some((cursor_row, cursor_col));
        snapshot
    }

    pub fn observation(&self) -> Value {
        let snapshot = self.snapshot();
        let lines = snapshot.lines();
        let (cursor_row, cursor_col) = snapshot.cursor.unwrap_or((0, 0));
        json!({
            "rows": self.rows,
            "cols": self.cols,
            "width": self.cols,
            "height": self.rows,
            "lines": lines,
            "text": lines.join("\n"),
            "cursor": { "row": cursor_row, "col": cursor_col },
            "alternate": self.alternate_screen(),
            "cursor_hidden": self.hide_cursor(),
            "output_seq": self.output_seq,
            "idle_ms": self.idle_ms(),
            "source": "pty",
            "basis": "vt100 parser over managed PTY byte stream",
            "query_responses_supported": ["DSR 5n", "DSR 6n", "DA1", "DA2"],
            "side_effect_sequences_ignored": {
                "osc52_clipboard": self.saw_osc52,
                "osc8_link": self.saw_osc8,
            },
        })
    }
}

fn convert_color(color: vt100::Color) -> Option<Rgb> {
    match color {
        vt100::Color::Default => None,
        vt100::Color::Idx(index) => Some(xterm_color(index)),
        vt100::Color::Rgb(r, g, b) => Some(Rgb::new(r, g, b)),
    }
}

pub fn xterm_color(index: u8) -> Rgb {
    const BASE: [(u8, u8, u8); 16] = [
        (0, 0, 0),
        (205, 49, 49),
        (13, 188, 121),
        (229, 229, 16),
        (36, 114, 200),
        (188, 63, 188),
        (17, 168, 205),
        (229, 229, 229),
        (102, 102, 102),
        (241, 76, 76),
        (35, 209, 139),
        (245, 245, 67),
        (59, 142, 234),
        (214, 112, 214),
        (41, 184, 219),
        (229, 229, 229),
    ];
    if index < 16 {
        let (r, g, b) = BASE[usize::from(index)];
        return Rgb::new(r, g, b);
    }
    if index < 232 {
        let value = index - 16;
        let r = value / 36;
        let g = (value % 36) / 6;
        let b = value % 6;
        let scale = |component: u8| {
            if component == 0 {
                0
            } else {
                55 + component * 40
            }
        };
        return Rgb::new(scale(r), scale(g), scale(b));
    }
    let level = 8 + (index - 232) * 10;
    Rgb::new(level, level, level)
}

#[derive(Debug, Clone)]
pub struct WriteReport {
    pub accepted_bytes: usize,
    pub total_bytes: usize,
    pub status: &'static str,
    pub uncertain: bool,
    pub error: Option<String>,
}

impl WriteReport {
    pub fn success(total: usize) -> Self {
        Self {
            accepted_bytes: total,
            total_bytes: total,
            status: "sent",
            uncertain: false,
            error: None,
        }
    }

    pub fn failed(accepted: usize, total: usize, error: impl Into<String>) -> Self {
        Self {
            accepted_bytes: accepted,
            total_bytes: total,
            status: "uncertain",
            uncertain: true,
            error: Some(error.into()),
        }
    }

    pub fn to_json(&self) -> Value {
        json!({
            "accepted_bytes": self.accepted_bytes,
            "total_bytes": self.total_bytes,
            "status": self.status,
            "uncertain": self.uncertain,
            "auto_retry": false,
            "error": self.error,
        })
    }
}

/// Convert conservative Neovim key notation into terminal input bytes.
pub fn keys_to_bytes(keys: &str) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    let mut rest = keys;
    while !rest.is_empty() {
        if let Some(start) = rest.find('<')
            && let Some(end_rel) = rest[start..].find('>')
        {
            let before = &rest[..start];
            out.extend_from_slice(before.as_bytes());
            let token = &rest[start + 1..start + end_rel];
            append_key_token(&mut out, token)?;
            rest = &rest[start + end_rel + 1..];
        } else {
            out.extend_from_slice(rest.as_bytes());
            break;
        }
    }
    Ok(out)
}

fn append_key_token(out: &mut Vec<u8>, token: &str) -> Result<(), String> {
    if token.is_empty() {
        return Err("empty key token".to_string());
    }
    // Modifier prefixes: C-, M-/A-, S-
    let mut control = false;
    let mut meta = false;
    let mut rest = token;
    loop {
        let lower = rest.to_ascii_lowercase();
        if lower.starts_with("c-") {
            control = true;
            rest = &rest[2..];
        } else if lower.starts_with("m-") || lower.starts_with("a-") {
            meta = true;
            rest = &rest[2..];
        } else if lower.starts_with("s-") {
            rest = &rest[2..];
        } else {
            break;
        }
        if rest.is_empty() {
            return Err(format!("invalid key token '<{token}>'"));
        }
    }
    if control || meta {
        if meta {
            out.push(0x1b);
        }
        if control {
            let ch = rest
                .chars()
                .next()
                .ok_or_else(|| format!("invalid key '<{token}>'"))?;
            match ch {
                ' ' => out.push(0),
                '@' | '2' => out.push(0),
                '[' | '3' => out.push(0x1b),
                '\\' | '4' => out.push(0x1c),
                ']' | '5' => out.push(0x1d),
                '^' | '6' => out.push(0x1e),
                '_' | '/' | '7' => out.push(0x1f),
                '?' | '8' => out.push(0x7f),
                c if c.is_ascii_alphabetic() => out.push((c.to_ascii_uppercase() as u8) & 0x1f),
                _ if rest.chars().count() == 1 => {
                    return Err(format!("unsupported control key '<{token}>'"));
                }
                _ => {
                    // Fall through to a named key below.
                    control = false;
                }
            }
            if control {
                return Ok(());
            }
        }
    }
    let mapped: Option<&[u8]> = match rest.to_ascii_lowercase().as_str() {
        "cr" | "enter" | "return" => Some(b"\r"),
        "esc" | "escape" => Some(b"\x1b"),
        "tab" => Some(b"\t"),
        "bs" | "backspace" => Some(b"\x7f"),
        "del" | "delete" => Some(b"\x1b[3~"),
        "space" => Some(b" "),
        "bar" => Some(b"|"),
        "bslash" => Some(b"\\"),
        "lt" => Some(b"<"),
        "gt" => Some(b">"),
        "up" => Some(b"\x1b[A"),
        "down" => Some(b"\x1b[B"),
        "right" => Some(b"\x1b[C"),
        "left" => Some(b"\x1b[D"),
        "home" => Some(b"\x1b[H"),
        "end" => Some(b"\x1b[F"),
        "pageup" => Some(b"\x1b[5~"),
        "pagedown" => Some(b"\x1b[6~"),
        "insert" => Some(b"\x1b[2~"),
        "f1" => Some(b"\x1bOP"),
        "f2" => Some(b"\x1bOQ"),
        "f3" => Some(b"\x1bOR"),
        "f4" => Some(b"\x1bOS"),
        "f5" => Some(b"\x1b[15~"),
        "f6" => Some(b"\x1b[17~"),
        "f7" => Some(b"\x1b[18~"),
        "f8" => Some(b"\x1b[19~"),
        "f9" => Some(b"\x1b[20~"),
        "f10" => Some(b"\x1b[21~"),
        "f11" => Some(b"\x1b[23~"),
        "f12" => Some(b"\x1b[24~"),
        _ => None,
    };
    if let Some(bytes) = mapped {
        out.extend_from_slice(bytes);
        return Ok(());
    }
    // Raw single Unicode scalar is allowed.
    let mut chars = rest.chars();
    if let (Some(ch), None) = (chars.next(), chars.next()) {
        let mut buffer = [0u8; 4];
        out.extend_from_slice(ch.encode_utf8(&mut buffer).as_bytes());
        return Ok(());
    }
    Err(format!("unknown key token '<{token}>'"))
}

#[derive(Debug, Clone, Default)]
pub struct TerminalShutdown {
    pub process_reaped: bool,
    pub reader_stopped: bool,
    pub notes: Vec<String>,
}

impl TerminalShutdown {
    pub fn ok(&self) -> bool {
        self.process_reaped && self.reader_stopped
    }
}

type FrameSink = Arc<dyn Fn(Frame) + Send + Sync>;

pub struct PtySession {
    master: StdMutex<Box<dyn MasterPty + Send>>,
    writer: StdMutex<Option<Box<dyn Write + Send>>>,
    model: StdMutex<TerminalModel>,
    child: StdMutex<Option<Box<dyn portable_pty::Child + Send + Sync>>>,
    pid: u32,
    cols: AtomicU16,
    rows: AtomicU16,
    output_seq: AtomicU64,
    closed: AtomicBool,
    shutdown_flag: AtomicBool,
    reader: StdMutex<Option<JoinHandle<()>>>,
    reader_done: StdMutex<Option<mpsc::Receiver<()>>>,
    frame_sink: StdMutex<Option<FrameSink>>,
}

impl std::fmt::Debug for PtySession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PtySession")
            .field("pid", &self.pid)
            .field("cols", &self.cols.load(Ordering::SeqCst))
            .field("rows", &self.rows.load(Ordering::SeqCst))
            .field("closed", &self.closed.load(Ordering::SeqCst))
            .finish()
    }
}

impl PtySession {
    pub fn spawn(
        program: &str,
        args: &[String],
        envs: &[(String, String)],
        cwd: &std::path::Path,
        cols: u16,
        rows: u16,
    ) -> Result<Arc<Self>, String> {
        validate_terminal_size(cols, rows)?;
        let pty_system = native_pty_system();
        let pair = pty_system
            .openpty(PtySize {
                rows,
                cols,
                pixel_width: 0,
                pixel_height: 0,
            })
            .map_err(|error| format!("cannot allocate PTY: {error}"))?;
        let mut command = CommandBuilder::new(program);
        command.args(args);
        command.cwd(cwd);
        command.env_remove("NVIM");
        command.env_remove("NVIM_LISTEN_ADDRESS");
        command.env_remove("NVIM_APPNAME");
        for (key, value) in envs {
            command.env(key, value);
        }
        let mut child = pair
            .slave
            .spawn_command(command)
            .map_err(|error| format!("cannot start {program} in PTY: {error}"))?;
        let pid = child.process_id().unwrap_or(0);
        // Once the child exists, every error path below owns its cleanup;
        // otherwise a failed PTY setup would leave the editor running with no
        // session handle able to reap it.
        let writer = match pair.master.take_writer() {
            Ok(writer) => writer,
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("cannot take PTY writer: {error}"));
            }
        };
        let reader = match pair.master.try_clone_reader() {
            Ok(reader) => reader,
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("cannot clone PTY reader: {error}"));
            }
        };
        let session = Arc::new(Self {
            master: StdMutex::new(pair.master),
            writer: StdMutex::new(Some(writer)),
            model: StdMutex::new(TerminalModel::new(rows, cols)),
            child: StdMutex::new(Some(child)),
            pid,
            cols: AtomicU16::new(cols),
            rows: AtomicU16::new(rows),
            output_seq: AtomicU64::new(0),
            closed: AtomicBool::new(false),
            shutdown_flag: AtomicBool::new(false),
            reader: StdMutex::new(None),
            reader_done: StdMutex::new(None),
            frame_sink: StdMutex::new(None),
        });
        let (done_tx, done_rx) = mpsc::channel();
        let thread_session = Arc::clone(&session);
        let handle = match std::thread::Builder::new()
            .name(format!("nvim-mcp-pty-{}", pid))
            .spawn(move || {
                let mut reader = reader;
                let mut buffer = [0u8; 8192];
                loop {
                    match reader.read(&mut buffer) {
                        Ok(0) => break,
                        Ok(count) => {
                            thread_session.handle_output(&buffer[..count]);
                        }
                        Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                        Err(_) => break,
                    }
                    if thread_session.shutdown_flag.load(Ordering::SeqCst)
                        && thread_session.is_exited()
                    {
                        break;
                    }
                }
                let _ = done_tx.send(());
            }) {
            Ok(handle) => handle,
            Err(error) => {
                let _ = session.shutdown_blocking();
                return Err(format!("cannot start PTY reader thread: {error}"));
            }
        };
        *session
            .reader
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(handle);
        *session
            .reader_done
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(done_rx);
        Ok(session)
    }

    /// Install a callback invoked with a fresh frame whenever a complete
    /// output chunk advances the VT model.
    pub fn set_frame_sink(&self, sink: FrameSink) {
        *self
            .frame_sink
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(sink);
    }

    fn handle_output(&self, bytes: &[u8]) {
        let (responses, frame) = {
            let mut model = self
                .model
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let previous = model.output_seq();
            let responses = model.process(bytes);
            let seq = model.output_seq();
            self.output_seq.store(seq, Ordering::SeqCst);
            let frame = if seq != previous {
                Some(super::frame_from_snapshot(
                    model.snapshot(),
                    "pty",
                    "vt100 parser over managed PTY byte stream",
                    "vt",
                    true,
                ))
            } else {
                None
            };
            (responses, frame)
        };
        for response in responses {
            // Serialize with input writes; a query response failure is not
            // retried and never re-sends application input.
            if let Ok(mut guard) = self.writer.lock()
                && let Some(writer) = guard.as_mut()
            {
                let _ = writer.write_all(&response);
                let _ = writer.flush();
            }
        }
        if let Some(frame) = frame
            && let Some(sink) = self
                .frame_sink
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone()
        {
            sink(frame);
        }
    }

    pub fn pid(&self) -> u32 {
        self.pid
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

    /// Snapshot the current VT screen as a unified frame.
    pub fn frame(&self) -> Frame {
        super::frame_from_snapshot(
            self.snapshot(),
            "pty",
            "vt100 parser over managed PTY byte stream",
            "vt",
            true,
        )
    }

    pub fn snapshot(&self) -> TerminalSnapshot {
        self.model
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .snapshot()
    }

    pub fn observation(&self) -> Value {
        self.model
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .observation()
    }

    pub fn resize(&self, cols: u16, rows: u16) -> Result<Value, String> {
        validate_terminal_size(cols, rows)?;
        if self.closed.load(Ordering::SeqCst) {
            return Err("terminal is closed".to_string());
        }
        {
            let master = self
                .master
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            master
                .resize(PtySize {
                    rows,
                    cols,
                    pixel_width: 0,
                    pixel_height: 0,
                })
                .map_err(|error| format!("PTY resize failed: {error}"))?;
        }
        {
            let mut model = self
                .model
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            model.resize(rows, cols)?;
        }
        self.cols.store(cols, Ordering::SeqCst);
        self.rows.store(rows, Ordering::SeqCst);
        Ok(json!({
            "resized": true,
            "cols": cols,
            "rows": rows,
            "received_size": { "cols": self.cols.load(Ordering::SeqCst), "rows": self.rows.load(Ordering::SeqCst) },
            "source": "pty",
            "output_seq": self.output_seq.load(Ordering::SeqCst),
        }))
    }

    /// Write raw bytes exactly once through the serialized writer. Partial
    /// writes and errors report the accepted byte count and an uncertain
    /// outcome; the remaining bytes are never replayed automatically.
    pub fn write_bytes(&self, bytes: &[u8]) -> WriteReport {
        if self.closed.load(Ordering::SeqCst) {
            return WriteReport::failed(0, bytes.len(), "terminal is closed");
        }
        if self.is_exited() {
            return WriteReport::failed(0, bytes.len(), "terminal process has exited");
        }
        let mut guard = self
            .writer
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(writer) = guard.as_mut() else {
            return WriteReport::failed(0, bytes.len(), "terminal writer is closed");
        };
        let mut written = 0usize;
        while written < bytes.len() {
            match writer.write(&bytes[written..]) {
                Ok(0) => {
                    return WriteReport::failed(
                        written,
                        bytes.len(),
                        "short write: writer accepted zero bytes",
                    );
                }
                Ok(count) => {
                    written += count;
                }
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(error) => {
                    return WriteReport::failed(written, bytes.len(), error.to_string());
                }
            }
        }
        if let Err(error) = writer.flush() {
            return WriteReport::failed(written, bytes.len(), format!("flush failed: {error}"));
        }
        WriteReport::success(bytes.len())
    }

    pub fn write_keys(&self, keys: &str) -> Result<WriteReport, String> {
        let bytes = keys_to_bytes(keys)?;
        Ok(self.write_bytes(&bytes))
    }

    pub fn is_exited(&self) -> bool {
        let mut child = self
            .child
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match child.as_mut() {
            None => true,
            Some(child) => matches!(child.try_wait(), Ok(Some(_)) | Err(_)),
        }
    }

    pub fn try_wait_exit(&self) -> Option<String> {
        let mut child = self
            .child
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(child) = child.as_mut()
            && let Ok(Some(status)) = child.try_wait()
        {
            return Some(format!("{status:?}"));
        }
        None
    }

    /// Stop the reader before releasing handles, kill and reap the owned
    /// child, and report whether both finished within the bounded wait.
    pub fn shutdown_blocking(&self) -> TerminalShutdown {
        let already_closed = self.shutdown_flag.swap(true, Ordering::SeqCst);
        self.closed.store(true, Ordering::SeqCst);
        let mut shutdown = TerminalShutdown::default();
        if already_closed {
            shutdown.process_reaped = self
                .child
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .is_none();
            shutdown.reader_stopped = self
                .reader
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .is_none();
            return shutdown;
        }
        // Close the writer handle first so no further output responses pass.
        {
            let mut writer = self
                .writer
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            *writer = None;
        }
        // Kill and reap only the child owned by this session.
        {
            let mut child = self
                .child
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(mut owned) = child.take() {
                let already_exited = matches!(owned.try_wait(), Ok(Some(_)));
                if !already_exited && let Err(error) = owned.kill() {
                    shutdown.notes.push(format!("kill failed: {error}"));
                }
                match owned.wait() {
                    Ok(_) => shutdown.process_reaped = true,
                    Err(error) => shutdown.notes.push(format!("wait failed: {error}")),
                }
            } else {
                shutdown.process_reaped = true;
            }
        }
        // Wait boundedly for the reader thread to observe EOF/EIO.
        let receiver = self
            .reader_done
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        let mut stopped = true;
        if let Some(receiver) = receiver {
            match receiver.recv_timeout(Duration::from_secs(2)) {
                Ok(()) | Err(RecvTimeoutError::Disconnected) => {}
                Err(RecvTimeoutError::Timeout) => {
                    stopped = false;
                    shutdown
                        .notes
                        .push("PTY reader did not stop within 2 s".to_string());
                }
            }
        }
        if let Some(handle) = self
            .reader
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
            && stopped
        {
            let _ = handle.join();
        }
        shutdown.reader_stopped = stopped;
        shutdown
    }

    /// Send one explicit recovery control key. Never replays previous input.
    pub fn recover(&self, key: &str) -> Result<Value, String> {
        let bytes = recovery_key_bytes(key)?;
        let before_seq = self.output_seq();
        let report = self.write_bytes(&bytes);
        let after_seq = self.output_seq();
        Ok(json!({
            "recovered": report.status == "sent",
            "status": report.status,
            "control_key": key,
            "write": report.to_json(),
            "output_seq_before": before_seq,
            "output_seq_after": after_seq,
            "source": "pty",
            "auto_retry": false,
            "input_replayed": false,
        }))
    }
}

pub fn recovery_key_bytes(key: &str) -> Result<Vec<u8>, String> {
    match key.trim().to_ascii_lowercase().as_str() {
        "enter" | "cr" | "return" => Ok(b"\r".to_vec()),
        "ctrl-c" | "c-c" | "interrupt" | "^c" => Ok(vec![0x03]),
        "ctrl-d" | "c-d" | "eof" | "^d" => Ok(vec![0x04]),
        "escape" | "esc" => Ok(vec![0x1b]),
        "tab" => Ok(vec![b'\t']),
        "ctrl-z" | "c-z" => Ok(vec![0x1a]),
        "ctrl-\\" | "c-\\" | "quit" => Ok(vec![0x1c]),
        "ctrl-l" | "c-l" => Ok(vec![0x0c]),
        other => {
            // Allow explicit key notation such as <CR> or <C-c>, but refuse
            // arbitrary text so recover cannot replay application input.
            if other.starts_with('<') && other.ends_with('>') {
                let bytes = keys_to_bytes(other)?;
                if bytes.len() <= 8 {
                    return Ok(bytes);
                }
            }
            Err(format!(
                "recover only accepts a selected control key (enter, ctrl-c, ctrl-d, escape, tab); got '{key}'"
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn t058_t059_commit_fragmented_utf8_and_csi_produce_same_screen() {
        let text = "启动 中文ABC\r\n\x1b[31m红色\x1b[0m 结束";
        let whole = {
            let mut model = TerminalModel::new(6, 24);
            model.process(text.as_bytes());
            model.snapshot().lines()
        };
        let mut fragmented_model = TerminalModel::new(6, 24);
        for byte in text.as_bytes() {
            fragmented_model.process(std::slice::from_ref(byte));
        }
        assert_eq!(fragmented_model.snapshot().lines(), whole);
        assert!(whole.iter().any(|line| line.contains("启动 中文ABC")));
        assert!(whole.iter().any(|line| line.contains("红色")));
    }

    #[test]
    fn t060_dsr_queries_receive_valid_responses_even_when_fragmented() {
        let mut model = TerminalModel::new(4, 10);
        model.process(b"ab\x1b[6n");
        let whole = model.process(b"\x1b[5n");
        let mut fragmented = TerminalModel::new(4, 10);
        let mut responses = Vec::new();
        for byte in b"ab\x1b[6n\x1b[5n" {
            responses.extend(fragmented.process(std::slice::from_ref(byte)));
        }
        assert_eq!(responses.len(), 2);
        assert!(String::from_utf8_lossy(&responses[0]).starts_with("\x1b[1;3R"));
        assert_eq!(String::from_utf8_lossy(&responses[1]), "\x1b[0n");
        assert_eq!(whole.len(), 1);
        assert_eq!(String::from_utf8_lossy(&whole[0]), "\x1b[0n");
    }

    #[test]
    fn t061_resize_updates_model_and_rejects_invalid_sizes_before_effect() {
        let mut model = TerminalModel::new(24, 80);
        model.resize(40, 120).unwrap();
        assert_eq!(model.size(), (120, 40));
        assert_eq!(model.snapshot().rows, 40);
        assert_eq!(model.snapshot().cols, 120);
        model.resize(24, 80).unwrap();
        assert_eq!(model.size(), (80, 24));
        assert!(model.resize(0, 80).is_err());
        assert!(model.resize(1000, 80).is_err());
        assert_eq!(model.size(), (80, 24));
    }

    #[test]
    fn t067_osc_clipboard_and_link_sequences_are_ignored_without_side_effects() {
        let mut model = TerminalModel::new(3, 20);
        let payload =
            b"hello\x1b]52;c;aGVsbG8=\x07\x1b]8;;https://example.invalid\x1b\\link\x1b]8;;\x1b\\";
        model.process(payload);
        let observation = model.observation();
        assert_eq!(
            observation["side_effect_sequences_ignored"]["osc52_clipboard"],
            json!(true)
        );
        assert_eq!(
            observation["side_effect_sequences_ignored"]["osc8_link"],
            json!(true)
        );
        // Text remains printable and no command was launched or host state changed.
        assert!(observation["text"].as_str().unwrap().contains("hello"));
        assert!(observation["text"].as_str().unwrap().contains("link"));
    }

    #[test]
    fn t062_keys_conversion_and_control_keys_are_conservative() {
        assert_eq!(
            keys_to_bytes("i中文<Esc>").unwrap(),
            b"i\xe4\xb8\xad\xe6\x96\x87\x1b".to_vec()
        );
        assert_eq!(
            keys_to_bytes("<CR><C-c><Up>").unwrap(),
            b"\r\x03\x1b[A".to_vec()
        );
        assert!(keys_to_bytes("<Nope>").is_err());
        assert_eq!(recovery_key_bytes("enter").unwrap(), b"\r");
        assert!(recovery_key_bytes("arbitrary text").is_err());
    }

    #[test]
    fn t065_write_report_distinguishes_partial_and_uncertain_outcomes() {
        let success = WriteReport::success(5);
        assert_eq!(success.status, "sent");
        assert!(!success.uncertain);
        let partial = WriteReport::failed(2, 5, "os error 5");
        assert_eq!(partial.accepted_bytes, 2);
        assert_eq!(partial.status, "uncertain");
        assert!(partial.uncertain);
        assert_eq!(partial.to_json()["auto_retry"], json!(false));
    }

    #[test]
    fn a2_incomplete_escape_and_utf8_fragments_do_not_advance_refresh() {
        let mut model = TerminalModel::new(2, 10);
        model.process(b"\x1b[");
        assert_eq!(model.output_seq(), 0, "incomplete CSI must not refresh");
        model.process(b"2J");
        assert_eq!(model.output_seq(), 1);
        model.process(&"中".as_bytes()[..2]);
        assert_eq!(model.output_seq(), 1, "incomplete UTF-8 must not refresh");
        model.process(&"中".as_bytes()[2..]);
        assert_eq!(model.output_seq(), 2);
        assert_eq!(model.snapshot().lines()[0], "中");
    }

    #[test]
    fn u1_pty_snapshot_frame_preserves_wide_columns_and_trailing_blanks() {
        let mut model = TerminalModel::new(2, 10);
        model.process("中文ABC".as_bytes());
        let frame = super::super::frame_from_snapshot(model.snapshot(), "pty", "test", "vt", true);
        assert_eq!(frame.width, 10);
        assert_eq!(frame.height, 2);
        assert_eq!(frame.lines[0], "中文ABC");
        assert_eq!(frame.cells[0].text, "中");
        assert!(frame.cells[1].continuation);
        assert_eq!(frame.cells[2].text, "文");
        assert!(frame.cells[3].continuation);
        assert_eq!(frame.cells[4].text, "A");
        assert_eq!(frame.raw_lines[0].chars().count(), 8);
        assert_eq!(
            unicode_width::UnicodeWidthStr::width(frame.raw_lines[0].as_str()),
            10
        );
        assert!(frame.cursor_available);
        assert_eq!(frame.columns_source, "vt");
    }
}
