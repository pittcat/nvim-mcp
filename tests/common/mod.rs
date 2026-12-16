//! Shared stdio MCP test client for the dedicated UI/terminal integration files.
#![allow(dead_code)]

use std::process::Stdio;
use std::time::Duration;

use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

const BIN: &str = env!("CARGO_BIN_EXE_nvim-mcp");

pub struct McpSession {
    child: tokio::process::Child,
    stdin: tokio::process::ChildStdin,
    lines: tokio::io::Lines<BufReader<tokio::process::ChildStdout>>,
    next_id: u64,
}

impl McpSession {
    pub async fn start() -> Result<Self, Box<dyn std::error::Error>> {
        Self::start_with_env(&[]).await
    }

    pub async fn start_with_env(envs: &[(&str, &str)]) -> Result<Self, Box<dyn std::error::Error>> {
        let mut command = tokio::process::Command::new(BIN);
        command
            .args(["--connect", "manual"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        for (key, value) in envs {
            command.env(key, value);
        }
        let mut child = command.spawn()?;
        let mut stdin = child.stdin.take().expect("stdin");
        let stdout = child.stdout.take().expect("stdout");
        let mut lines = BufReader::new(stdout).lines();
        let init = serde_json::json!({
            "jsonrpc":"2.0","id":0,"method":"initialize",
            "params":{"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"ui-test","version":"1"}}
        });
        stdin.write_all(format!("{init}\n").as_bytes()).await?;
        stdin
            .write_all(b"{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n")
            .await?;
        stdin.flush().await?;
        loop {
            let line = tokio::time::timeout(Duration::from_secs(10), lines.next_line())
                .await??
                .expect("line");
            let value: serde_json::Value = serde_json::from_str(&line)?;
            if value.get("id") == Some(&serde_json::json!(0)) {
                break;
            }
        }
        Ok(Self {
            child,
            stdin,
            lines,
            next_id: 1,
        })
    }

    pub async fn call(
        &mut self,
        name: &str,
        arguments: serde_json::Value,
    ) -> Result<serde_json::Value, Box<dyn std::error::Error>> {
        self.call_raw(name, arguments)
            .await
            .map_err(|error| Box::new(std::io::Error::other(error)) as Box<dyn std::error::Error>)
    }

    pub async fn call_response(
        &mut self,
        name: &str,
        arguments: serde_json::Value,
    ) -> Result<serde_json::Value, String> {
        let id = self.next_id;
        self.next_id += 1;
        let request = serde_json::json!({
            "jsonrpc":"2.0","id":id,"method":"tools/call",
            "params":{"name":name,"arguments":arguments}
        });
        self.stdin
            .write_all(format!("{}\n", request).as_bytes())
            .await
            .map_err(|error| error.to_string())?;
        let _ = self.stdin.flush().await;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        loop {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                return Err("response timeout".to_string());
            }
            let line = match tokio::time::timeout(remaining, self.lines.next_line()).await {
                Ok(Ok(Some(line))) => line,
                Ok(Ok(None)) => return Err("server closed".to_string()),
                Ok(Err(error)) => return Err(error.to_string()),
                Err(_) => return Err("response timeout".to_string()),
            };
            let value: serde_json::Value = match serde_json::from_str(&line) {
                Ok(value) => value,
                Err(_) => continue,
            };
            if value.get("id") != Some(&serde_json::json!(id)) {
                continue;
            }
            if let Some(error) = value.get("error") {
                return Err(error.to_string());
            }
            return Ok(value);
        }
    }

    pub async fn call_raw(
        &mut self,
        name: &str,
        arguments: serde_json::Value,
    ) -> Result<serde_json::Value, String> {
        let id = self.next_id;
        self.next_id += 1;
        let request = serde_json::json!({
            "jsonrpc":"2.0","id":id,"method":"tools/call",
            "params":{"name":name,"arguments":arguments}
        });
        if let Err(error) = self
            .stdin
            .write_all(format!("{}\n", request).as_bytes())
            .await
        {
            return Err(error.to_string());
        }
        let _ = self.stdin.flush().await;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        loop {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                return Err("response timeout".to_string());
            }
            let line = match tokio::time::timeout(remaining, self.lines.next_line()).await {
                Ok(Ok(Some(line))) => line,
                Ok(Ok(None)) => return Err("server closed".to_string()),
                Ok(Err(error)) => return Err(error.to_string()),
                Err(_) => return Err("response timeout".to_string()),
            };
            let value: serde_json::Value = match serde_json::from_str(&line) {
                Ok(value) => value,
                Err(_) => continue,
            };
            if value.get("id") != Some(&serde_json::json!(id)) {
                continue;
            }
            if let Some(error) = value.get("error") {
                return Err(error.to_string());
            }
            let text = value
                .pointer("/result/content/0/text")
                .and_then(|text| text.as_str())
                .unwrap_or("");
            if let Ok(parsed) = serde_json::from_str(text) {
                return Ok(parsed);
            }
            return Ok(value);
        }
    }

    pub async fn close(mut self) {
        drop(self.stdin);
        let _ = tokio::time::timeout(Duration::from_secs(5), self.child.kill()).await;
        let _ = self.child.wait().await;
    }
}

pub fn find_binary(name: &str) -> String {
    std::process::Command::new("which")
        .arg(name)
        .output()
        .ok()
        .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_string())
        .filter(|path| !path.is_empty())
        .unwrap_or_else(|| name.to_string())
}
