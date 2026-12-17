//! Shared helpers for the debug integration tests.
#![allow(dead_code)]

use std::fmt;

use rmcp::{
    model::{CallToolRequestParams, CallToolResult},
    serde_json::{Map, Value},
    service::{RoleClient, RunningService, ServiceExt},
    transport::{ConfigureCommandExt, TokioChildProcess},
};
use tokio::process::Command;

use crate::test_utils::*;

pub type Mcp = RunningService<RoleClient, ()>;
pub type TestResult = Result<(), Box<dyn std::error::Error>>;

/// A tool call that failed. `data` is the structured payload of an MCP error.
#[derive(Debug, Clone)]
pub struct ToolError {
    pub message: String,
    pub data: Option<Value>,
}

impl ToolError {
    pub fn contains(&self, needle: &str) -> bool {
        self.message.contains(needle)
    }
}

impl fmt::Display for ToolError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ToolError {}

pub fn request(name: &str, arguments: Value) -> CallToolRequestParams {
    let mut map = Map::new();
    if let Some(object) = arguments.as_object() {
        for (key, value) in object {
            map.insert(key.clone(), value.clone());
        }
    }
    CallToolRequestParams {
        name: name.to_string().into(),
        arguments: Some(map),
        meta: None,
        task: None,
    }
}

pub fn text_of(result: &CallToolResult) -> String {
    result
        .content
        .first()
        .and_then(|content| content.as_text())
        .map(|text| text.text.clone())
        .unwrap_or_default()
}

/// Start the compiled server over stdio in manual connect mode.
pub async fn mcp_service() -> Mcp {
    let command = Command::new(get_compiled_binary()).configure(|cmd| {
        cmd.args(["--connect", "manual"]);
    });
    ().serve(TokioChildProcess::new(command).expect("spawn nvim-mcp"))
        .await
        .expect("serve nvim-mcp")
}

/// Call a tool and parse its JSON answer.
pub async fn call(service: &Mcp, name: &str, arguments: Value) -> Result<Value, ToolError> {
    match service.call_tool(request(name, arguments)).await {
        Ok(result) => {
            let text = text_of(&result);
            serde_json::from_str(&text).map_err(|e| ToolError {
                message: format!("{name} returned invalid JSON: {e}: {text}"),
                data: None,
            })
        }
        Err(rmcp::ServiceError::McpError(e)) => Err(ToolError {
            message: e.message.to_string(),
            data: e.data,
        }),
        Err(e) => Err(ToolError {
            message: e.to_string(),
            data: None,
        }),
    }
}

pub fn fixture(name: &str) -> String {
    get_testdata_path(name).to_string_lossy().to_string()
}

pub fn array(value: &Value) -> &Vec<Value> {
    value
        .as_array()
        .unwrap_or_else(|| panic!("expected array, got {value}"))
}

pub fn find(items: &[Value], predicate: impl Fn(&Value) -> bool) -> &Value {
    items
        .iter()
        .find(|item| predicate(item))
        .unwrap_or_else(|| panic!("no matching record in {items:?}"))
}

/// Whether a process with this PID still exists. A detection failure is an
/// error instead of being treated as "no process".
pub fn process_exists(pid: u32) -> Result<bool, String> {
    if std::path::Path::new("/proc").is_dir() {
        return Ok(std::path::Path::new(&format!("/proc/{pid}")).exists());
    }
    let status = std::process::Command::new("kill")
        .args(["-0", &pid.to_string()])
        .status()
        .map_err(|e| format!("cannot run kill -0 for pid {pid}: {e}"))?;
    match status.code() {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        _ => Err(format!("kill -0 failed for pid {pid}: {status}")),
    }
}

/// PIDs of running processes whose command line contains `token`. Detection
/// command failures are reported instead of being treated as zero matches.
pub fn processes_with(token: &str) -> Result<Vec<u32>, String> {
    let proc_dir = std::path::Path::new("/proc");
    if proc_dir.is_dir() {
        let entries = std::fs::read_dir(proc_dir).map_err(|e| format!("cannot list /proc: {e}"))?;
        let mut pids = Vec::new();
        for entry in entries.flatten() {
            let Some(pid) = entry
                .file_name()
                .to_str()
                .and_then(|name| name.parse::<u32>().ok())
            else {
                continue;
            };
            let Ok(cmdline) = std::fs::read(entry.path().join("cmdline")) else {
                continue;
            };
            let text = String::from_utf8_lossy(&cmdline).replace('\0', " ");
            if text.contains(token) && pid != std::process::id() {
                pids.push(pid);
            }
        }
        return Ok(pids);
    }
    let output = std::process::Command::new("pgrep")
        .args(["-f", token])
        .output()
        .map_err(|e| format!("cannot run pgrep: {e}"))?;
    if !output.status.success() && output.status.code() != Some(1) {
        return Err(format!(
            "pgrep failed with {}: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| line.trim().parse::<u32>().ok())
        .collect())
}

/// Number of private experiment directories currently in the user-private
/// sandbox parent. Test token directories are not counted.
pub fn private_dirs() -> Result<usize, String> {
    let parent = crate::server::debug::recovery::parent_dir();
    let entries = match std::fs::read_dir(&parent) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        Err(error) => return Err(format!("cannot list sandbox parent: {error}")),
    };
    let mut count = 0;
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if name.starts_with("nvim-mcp-dbg-") && !name.starts_with("nvim-mcp-dbg-test-") {
            count += 1;
        }
    }
    Ok(count)
}

/// Take the global test lock. A test that panicked while holding it does not
/// block the others.
pub fn test_lock() -> std::sync::MutexGuard<'static, ()> {
    NEOVIM_TEST_MUTEX
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// A configuration that blocks start-up without pumping the event loop.
pub const BUSY_INIT: &str = "local t = vim.uv.hrtime() while vim.uv.hrtime() - t < 60e9 do end";

/// A temporary directory whose name carries a unique token.
pub fn token_dir(token: &str) -> tempfile::TempDir {
    tempfile::Builder::new()
        .prefix(&format!("nvim-mcp-dbg-test-{token}-"))
        .tempdir()
        .expect("temp dir")
}
