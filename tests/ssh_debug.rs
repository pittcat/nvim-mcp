//! U10 SSH stdio protocol and failure-mode checks over an isolated local
//! OpenSSH daemon. These tests exercise the real SSH transport boundary and
//! strict stdout protocol framing; they do not claim a separate host/VM
//! filesystem boundary (that requires the external H01–H05 check).

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

const INITIALIZE: &str = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"ssh-debug-test","version":"1.0"}}}"#;
const INITIALIZED: &str = r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#;
const TOOLS_LIST: &str = r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#;

fn binary() -> &'static str {
    env!("CARGO_BIN_EXE_nvim-mcp")
}

fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

fn sshd_binary() -> Option<PathBuf> {
    for path in [
        "/usr/sbin/sshd",
        "/usr/local/sbin/sshd",
        "/opt/homebrew/sbin/sshd",
    ] {
        let candidate = PathBuf::from(path);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

fn command_available(name: &str) -> bool {
    std::process::Command::new("which")
        .arg(name)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
}

struct SshdFixture {
    dir: TempDir,
    port: u16,
    key: PathBuf,
    known_hosts: PathBuf,
    authorized_keys: PathBuf,
    sshd: tokio::process::Child,
}

impl Drop for SshdFixture {
    fn drop(&mut self) {
        let _ = self.sshd.start_kill();
    }
}

fn run_keygen(args: &[&str]) -> Result<(), Box<dyn std::error::Error>> {
    let status = std::process::Command::new("ssh-keygen")
        .args(args)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()?;
    if !status.success() {
        return Err(format!("ssh-keygen failed: {args:?}").into());
    }
    Ok(())
}

impl SshdFixture {
    async fn start() -> Result<Option<Self>, Box<dyn std::error::Error>> {
        let Some(sshd_bin) = sshd_binary() else {
            eprintln!("local sshd unavailable; skipping real-SSH loopback check");
            return Ok(None);
        };
        if !command_available("ssh") || !command_available("ssh-keygen") {
            eprintln!("ssh client tooling unavailable; skipping real-SSH loopback check");
            return Ok(None);
        }
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        let host_key = root.join("host_ed25519");
        let user_key = root.join("user_ed25519");
        let wrong_key = root.join("wrong_ed25519");
        run_keygen(&[
            "-q",
            "-t",
            "ed25519",
            "-N",
            "",
            "-f",
            &host_key.to_string_lossy(),
        ])?;
        run_keygen(&[
            "-q",
            "-t",
            "ed25519",
            "-N",
            "",
            "-f",
            &user_key.to_string_lossy(),
        ])?;
        run_keygen(&[
            "-q",
            "-t",
            "ed25519",
            "-N",
            "",
            "-f",
            &wrong_key.to_string_lossy(),
        ])?;
        let authorized = root.join("authorized_keys");
        std::fs::copy(root.join("user_ed25519.pub"), &authorized)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            for path in [&host_key, &user_key, &wrong_key, &authorized] {
                std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
            }
            std::fs::set_permissions(root, std::fs::Permissions::from_mode(0o700))?;
        }
        let port = {
            let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
            listener.local_addr()?.port()
        };
        let config = root.join("sshd_config");
        let log = root.join("sshd.log");
        let pidfile = root.join("sshd.pid");
        let user = std::process::Command::new("id")
            .arg("-un")
            .output()
            .ok()
            .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_string())
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| "nobody".to_string());
        std::fs::write(
            &config,
            format!(
                "Port {port}\nListenAddress 127.0.0.1\nAddressFamily inet\nHostKey {}\nPidFile {}\nAuthorizedKeysFile {}\nPasswordAuthentication no\nKbdInteractiveAuthentication no\nPubkeyAuthentication yes\nChallengeResponseAuthentication no\nUsePAM no\nStrictModes no\nPermitRootLogin no\nAllowUsers {user}\nLogLevel VERBOSE\n",
                host_key.display(),
                pidfile.display(),
                authorized.display()
            ),
        )?;
        let sshd = tokio::process::Command::new(&sshd_bin)
            .args([
                "-D",
                "-f",
                config.to_str().unwrap(),
                "-E",
                log.to_str().unwrap(),
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        let started = Instant::now();
        loop {
            if tokio::net::TcpStream::connect(("127.0.0.1", port))
                .await
                .is_ok()
            {
                break;
            }
            if started.elapsed() > Duration::from_secs(10) {
                let text = std::fs::read_to_string(&log).unwrap_or_default();
                return Err(format!("local sshd did not listen on port {port}: {text}").into());
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        let host_pub = std::fs::read_to_string(root.join("host_ed25519.pub"))?;
        let mut parts = host_pub.split_whitespace();
        let key_type = parts.next().unwrap_or_default();
        let key_data = parts.next().unwrap_or_default();
        assert!(!key_type.is_empty() && !key_data.is_empty());
        let known_hosts = root.join("known_hosts");
        std::fs::write(
            &known_hosts,
            format!("[127.0.0.1]:{port} {key_type} {key_data}\n"),
        )?;
        Ok(Some(Self {
            dir,
            port,
            key: user_key,
            known_hosts,
            authorized_keys: authorized,
            sshd,
        }))
    }

    fn root(&self) -> &Path {
        self.dir.path()
    }

    fn wrong_key(&self) -> PathBuf {
        self.dir.path().join("wrong_ed25519")
    }

    fn command_with_options(&self, key: &Path) -> tokio::process::Command {
        let mut command = tokio::process::Command::new("ssh");
        command.args([
            "-T",
            "-p",
            &self.port.to_string(),
            "-i",
            key.to_str().unwrap(),
            "-o",
            "IdentitiesOnly=yes",
            "-o",
            "BatchMode=yes",
            "-o",
            "StrictHostKeyChecking=yes",
            "-o",
            &format!("UserKnownHostsFile={}", self.known_hosts.display()),
            "-o",
            "ConnectTimeout=5",
            "-o",
            "LogLevel=ERROR",
            "127.0.0.1",
        ]);
        command
    }

    fn command(&self, remote_command: &str) -> tokio::process::Command {
        let mut command = self.command_with_options(&self.key);
        command.arg(remote_command);
        command
    }
}

async fn run_stdio_command(
    mut command: tokio::process::Command,
    requests: &str,
    timeout: Duration,
) -> Result<(Option<i32>, String, String), Box<dyn std::error::Error>> {
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command.spawn()?;
    let mut stdin = child.stdin.take().expect("stdin");
    stdin.write_all(requests.as_bytes()).await?;
    stdin.shutdown().await?;
    drop(stdin);
    let output = tokio::time::timeout(timeout, child.wait_with_output())
        .await
        .map_err(|_| "stdio command timed out".to_string())?
        .map_err(|error| error.to_string())?;
    Ok((
        output.status.code(),
        String::from_utf8_lossy(&output.stdout).to_string(),
        String::from_utf8_lossy(&output.stderr).to_string(),
    ))
}

async fn run_mcp_over_ssh(
    mut command: tokio::process::Command,
    timeout: Duration,
) -> Result<(Option<i32>, String, String), Box<dyn std::error::Error>> {
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command.spawn()?;
    let mut stdin = child.stdin.take().expect("stdin");
    let stdout = child.stdout.take().expect("stdout");
    let stderr = child.stderr.take().expect("stderr");
    let stderr_task = tokio::spawn(async move {
        let mut text = String::new();
        BufReader::new(stderr)
            .read_to_string(&mut text)
            .await
            .map(|_| text)
            .unwrap_or_default()
    });
    let mut lines = BufReader::new(stdout).lines();
    let mut collected = Vec::new();
    for request in [INITIALIZE, INITIALIZED, TOOLS_LIST] {
        stdin.write_all(format!("{request}\n").as_bytes()).await?;
        stdin.flush().await?;
        if request.contains("notifications/") {
            continue;
        }
        let line = tokio::time::timeout(timeout, lines.next_line())
            .await
            .map_err(|_| "remote MCP response timeout".to_string())?
            .map_err(|error| error.to_string())?
            .ok_or("remote stdout closed before MCP response")?;
        collected.push(line);
    }
    drop(stdin);
    loop {
        match tokio::time::timeout(Duration::from_secs(5), lines.next_line()).await {
            Ok(Ok(Some(line))) => collected.push(line),
            Ok(Ok(None)) => break,
            Ok(Err(error)) => return Err(error.to_string().into()),
            Err(_) => break,
        }
    }
    let output = tokio::time::timeout(Duration::from_secs(10), child.wait())
        .await
        .map_err(|_| "remote MCP exit timeout".to_string())??;
    let stderr = stderr_task.await.unwrap_or_default();
    Ok((output.code(), collected.join("\n"), stderr))
}

fn parse_protocol_frames(stdout: &str) -> Result<Vec<Value>, String> {
    let mut frames = Vec::new();
    for line in stdout.lines() {
        if line.trim().is_empty() {
            continue;
        }
        let value: Value = serde_json::from_str(line)
            .map_err(|error| format!("non-protocol stdout line {line:?}: {error}"))?;
        if value.get("jsonrpc") != Some(&json!("2.0")) {
            return Err(format!("stdout line is not JSON-RPC: {line:?}"));
        }
        frames.push(value);
    }
    Ok(frames)
}

fn process_exists(pid: u32) -> bool {
    std::process::Command::new("kill")
        .args(["-0", &pid.to_string()])
        .stderr(Stdio::null())
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
}

#[tokio::test]
async fn remote_ssh_stdio_keeps_protocol_and_remote_paths() -> Result<(), Box<dyn std::error::Error>>
{
    let Some(fixture) = SshdFixture::start().await? else {
        return Ok(());
    };
    let remote_project = fixture.root().join("远端 项目 空格");
    let remote_home = fixture.root().join("remote-home");
    std::fs::create_dir_all(&remote_project)?;
    std::fs::create_dir_all(&remote_home)?;
    let log_name = format!("remote-ssh-{}.log", std::process::id());
    let remote_log = remote_project.join(&log_name);
    let local_log = std::env::current_dir()?.join(&log_name);
    let remote_command = format!(
        "cd {} && env HOME={} XDG_CONFIG_HOME={} XDG_DATA_HOME={} {} --connect manual --log-file {} --log-level info",
        shell_quote(&remote_project.display().to_string()),
        shell_quote(&remote_home.display().to_string()),
        shell_quote(&remote_home.join("config").display().to_string()),
        shell_quote(&remote_home.join("data").display().to_string()),
        shell_quote(binary()),
        shell_quote(&log_name),
    );
    let (code, stdout, stderr) =
        run_mcp_over_ssh(fixture.command(&remote_command), Duration::from_secs(15)).await?;
    assert_eq!(code, Some(0), "stderr: {stderr}\nstdout: {stdout}");
    let frames = parse_protocol_frames(&stdout).map_err(std::io::Error::other)?;
    assert!(
        frames
            .iter()
            .any(|frame| frame["id"] == 1 && frame["result"]["serverInfo"].is_object()),
        "initialize response missing over SSH: {stdout}"
    );
    let tools = frames
        .iter()
        .find(|frame| frame["id"] == 2)
        .and_then(|frame| frame["result"]["tools"].as_array())
        .ok_or("tools/list response missing")?;
    for required in ["debug_breakpoint", "debug_stack", "debug_reproduce_issue"] {
        assert!(
            tools
                .iter()
                .any(|tool| tool["name"].as_str() == Some(required)),
            "tool {required} missing over SSH"
        );
    }
    assert!(
        remote_log.is_file(),
        "remote relative log was not created on the remote side: {}",
        remote_log.display()
    );
    assert!(
        std::fs::read_to_string(&remote_log)?.contains("Starting nvim-mcp"),
        "remote log did not record server startup"
    );
    assert!(
        !local_log.exists(),
        "remote relative log must not be created on the local side: {}",
        local_log.display()
    );
    assert!(stderr.trim().is_empty(), "SSH stderr leaked: {stderr}");
    Ok(())
}

#[tokio::test]
async fn ssh_host_key_and_authentication_fail_closed() -> Result<(), Box<dyn std::error::Error>> {
    let Some(fixture) = SshdFixture::start().await? else {
        return Ok(());
    };
    let empty_known_hosts = fixture.root().join("empty_known_hosts");
    std::fs::write(&empty_known_hosts, "")?;
    let mut command = tokio::process::Command::new("ssh");
    command.args([
        "-T",
        "-p",
        &fixture.port.to_string(),
        "-i",
        fixture.key.to_str().unwrap(),
        "-o",
        "IdentitiesOnly=yes",
        "-o",
        "BatchMode=yes",
        "-o",
        "StrictHostKeyChecking=yes",
        "-o",
        &format!("UserKnownHostsFile={}", empty_known_hosts.display()),
        "-o",
        "ConnectTimeout=5",
        "127.0.0.1",
        "true",
    ]);
    let (host_code, host_stdout, host_stderr) =
        run_stdio_command(command, "", Duration::from_secs(10)).await?;
    assert_ne!(host_code, Some(0), "unknown host key must fail");
    assert!(
        host_stdout.trim().is_empty(),
        "host-key failure wrote stdout: {host_stdout}"
    );
    let host_text = host_stderr.to_lowercase();
    assert!(
        host_text.contains("host key verification failed")
            || host_text.contains("host key")
            || host_text.contains("no matching host key"),
        "unexpected host-key stderr: {host_stderr}"
    );

    let (auth_code, auth_stdout, auth_stderr) = run_stdio_command(
        fixture.command_with_options(&fixture.wrong_key()),
        "",
        Duration::from_secs(10),
    )
    .await?;
    assert_ne!(auth_code, Some(0), "unauthorized key must fail");
    assert!(
        auth_stdout.trim().is_empty(),
        "auth failure wrote stdout: {auth_stdout}"
    );
    let auth_text = auth_stderr.to_lowercase();
    assert!(
        auth_text.contains("permission denied") || auth_text.contains("publickey"),
        "unexpected auth stderr: {auth_stderr}"
    );
    let _ = &fixture.authorized_keys;
    Ok(())
}

#[tokio::test]
async fn ssh_missing_binary_and_stdout_banner_are_diagnosable()
-> Result<(), Box<dyn std::error::Error>> {
    let Some(fixture) = SshdFixture::start().await? else {
        return Ok(());
    };
    let requests = format!("{INITIALIZE}\n{INITIALIZED}\n{TOOLS_LIST}\n");

    let missing_cmd = "sh -c 'exec /definitely/missing/nvim-mcp --connect manual'";
    let (missing_code, missing_stdout, missing_stderr) = run_stdio_command(
        fixture.command(missing_cmd),
        &requests,
        Duration::from_secs(10),
    )
    .await?;
    assert_ne!(missing_code, Some(0), "missing remote binary must fail");
    assert!(
        !missing_stdout.contains("serverInfo"),
        "missing binary must not produce an MCP response or local fallback: {missing_stdout}"
    );
    let missing_text = missing_stderr.to_lowercase();
    assert!(
        missing_text.contains("not found") || missing_text.contains("no such file"),
        "missing binary diagnostic was unclear: {missing_stderr}"
    );

    let banner_cmd = format!(
        "sh -c 'printf \"%s\\n\" remote-login-banner; exec {} --connect manual'",
        shell_quote(binary())
    );
    let (banner_code, banner_stdout, banner_stderr) = run_stdio_command(
        fixture.command(&banner_cmd),
        &requests,
        Duration::from_secs(20),
    )
    .await?;
    assert_eq!(banner_code, Some(0), "banner child failed: {banner_stderr}");
    assert!(
        banner_stdout.lines().next() == Some("remote-login-banner"),
        "banner not observed in raw stdout: {banner_stdout}"
    );
    let parse_error = parse_protocol_frames(&banner_stdout)
        .expect_err("stdout banner must fail strict MCP framing");
    assert!(
        parse_error.contains("non-protocol stdout line")
            && parse_error.contains("remote-login-banner"),
        "banner framing diagnostic lacked context: {parse_error}"
    );
    Ok(())
}

#[tokio::test]
async fn ssh_disconnect_reaps_remote_stdio_server() -> Result<(), Box<dyn std::error::Error>> {
    let Some(fixture) = SshdFixture::start().await? else {
        return Ok(());
    };
    let remote_home = fixture.root().join("disconnect-home");
    std::fs::create_dir_all(&remote_home)?;
    let pid_file = remote_home.join("remote-server.pid");
    let remote_cmd = format!(
        "sh -c 'echo $$ > {}; exec env HOME={} {} --connect manual'",
        shell_quote(&pid_file.display().to_string()),
        shell_quote(&remote_home.display().to_string()),
        shell_quote(binary()),
    );
    let mut command = fixture.command(&remote_cmd);
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command.spawn()?;
    let mut stdin = child.stdin.take().expect("stdin");
    let stdout = child.stdout.take().expect("stdout");
    let mut lines = BufReader::new(stdout).lines();
    stdin
        .write_all(format!("{INITIALIZE}\n").as_bytes())
        .await?;
    stdin.flush().await?;
    let first = tokio::time::timeout(Duration::from_secs(15), lines.next_line())
        .await
        .map_err(|_| "remote initialize timed out".to_string())?
        .map_err(|error| error.to_string())?
        .ok_or("remote stdout closed before initialize response")?;
    let frame: Value = serde_json::from_str(&first)?;
    assert_eq!(frame["id"], 1, "unexpected frame: {first}");
    let pid_text = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Ok(text) = std::fs::read_to_string(&pid_file) {
                if let Ok(pid) = text.trim().parse::<u32>() {
                    return Ok::<u32, std::io::Error>(pid);
                }
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .map_err(|_| "remote pid file timeout".to_string())??;
    assert!(process_exists(pid_text), "remote server pid is not running");
    // Simulate the SSH link dropping after initialize.
    child.start_kill()?;
    let _ = child.wait().await;
    drop(stdin);
    let deadline = Instant::now() + Duration::from_secs(8);
    while process_exists(pid_text) && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        !process_exists(pid_text),
        "remote stdio server pid {pid_text} survived SSH disconnect"
    );
    Ok(())
}
