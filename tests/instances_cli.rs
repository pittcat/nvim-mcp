use std::process::{Command, Output};

const BIN: &str = env!("CARGO_BIN_EXE_nvim-mcp");

fn run(args: &[&str]) -> Output {
    Command::new(BIN).args(args).output().expect("run nvim-mcp")
}

fn stderr(output: &Output) -> String {
    String::from_utf8(output.stderr.clone()).unwrap()
}

fn stdout(output: &Output) -> String {
    String::from_utf8(output.stdout.clone()).unwrap()
}

/// A TCP target that is refused reports a connection failure (exit 1).
#[test]
fn ipv4_tcp_target_that_is_refused_fails_cleanly() {
    let output = run(&["--connect", "127.0.0.1:1"]);
    assert!(!output.status.success(), "should fail to connect");
    assert_eq!(
        output.status.code(),
        Some(1),
        "connection failure exit code"
    );
    let err = stderr(&output);
    assert!(
        err.contains("Failed to connect to 127.0.0.1:1"),
        "stderr should report the connection failure: {err}"
    );
}

/// A bracketed IPv6 target is classified as TCP, not as a path.
#[test]
fn bracketed_ipv6_target_is_treated_as_tcp() {
    let output = run(&["--connect", "[::1]:1"]);
    assert!(!output.status.success(), "should fail to connect");
    assert_eq!(
        output.status.code(),
        Some(1),
        "connection failure exit code"
    );
    let err = stderr(&output);
    assert!(
        err.contains("Failed to connect to [::1]:1"),
        "stderr should report the IPv6 connection failure: {err}"
    );
}

/// An absolute path whose parent directory does not exist is rejected at parse
/// time (clap exit code 2), never treated as a TCP host.
#[test]
fn absolute_path_with_missing_parent_is_rejected() {
    let output = run(&["--connect", "/definitely/missing/dir/nvim.sock"]);
    assert_eq!(output.status.code(), Some(2), "clap parse error exit code");
    let err = stderr(&output);
    assert!(
        err.contains("Invalid target"),
        "stderr should explain: {err}"
    );
}

/// An absolute socket path with an existing parent is a valid target; when
/// nothing listens there, the connection is refused (exit 1).
#[test]
fn socket_path_with_existing_parent_but_no_server_fails_cleanly() {
    let output = run(&["--connect", "/tmp/nvim-mcp-instances-cli-missing.sock"]);
    assert_eq!(
        output.status.code(),
        Some(1),
        "connection failure exit code"
    );
    let err = stderr(&output);
    assert!(
        err.contains("Failed to connect"),
        "stderr should report the connection failure: {err}"
    );
}

#[cfg(unix)]
mod discovery {
    use super::{BIN, stderr, stdout};
    use serde_json::Value;
    use std::path::{Path, PathBuf};
    use std::process::{Child, Command, Output, Stdio};
    use std::time::{Duration, Instant};

    /// Isolated discovery directories so the host's real Neovim instances are
    /// never considered.
    struct Sandbox {
        temp: tempfile::TempDir,
        runtime: PathBuf,
        plugin: PathBuf,
    }

    impl Sandbox {
        fn new() -> Self {
            let temp = tempfile::TempDir::new().expect("tempdir");
            let runtime = temp.path().join("runtime");
            let plugin = temp.path().join("plugin");
            std::fs::create_dir_all(&runtime).expect("runtime dir");
            std::fs::create_dir_all(&plugin).expect("plugin dir");
            Self {
                temp,
                runtime,
                plugin,
            }
        }

        fn project(&self, name: &str) -> PathBuf {
            let dir = self.temp.path().join(name);
            std::fs::create_dir_all(dir.join("src")).expect("project dir");
            std::fs::write(dir.join("src/main.rs"), "fn main() {}\n").expect("fixture file");
            std::fs::canonicalize(dir).expect("canonical project dir")
        }

        fn run_in(&self, cwd: &Path, args: &[&str]) -> Output {
            Command::new(BIN)
                .args(args)
                .current_dir(cwd)
                .env("NVIM_MCP_PLUGIN_DIR", &self.plugin)
                .env("NVIM_MCP_RUNTIME_DIR", &self.runtime)
                .env_remove("NVIM")
                .output()
                .expect("run nvim-mcp")
        }

        fn start_nvim(&self, socket_name: &str, cwd: &Path, file: Option<&Path>) -> Nvim {
            let socket = self.runtime.join(socket_name);
            let mut command = Command::new("nvim");
            command
                .args(["-n", "-i", "NONE", "-u", "NONE", "--headless", "--listen"])
                .arg(&socket)
                .current_dir(cwd)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            if let Some(file) = file {
                command.arg(file);
            }
            let mut child = command.spawn().expect("start nvim");
            let started = Instant::now();
            loop {
                if std::os::unix::net::UnixStream::connect(&socket).is_ok() {
                    break;
                }
                if started.elapsed() >= Duration::from_secs(10) {
                    let _ = child.kill();
                    panic!("nvim did not listen on {}", socket.display());
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            Nvim { child, socket }
        }
    }

    struct Nvim {
        child: Child,
        socket: PathBuf,
    }

    impl Nvim {
        fn pid(&self) -> u64 {
            self.child.id() as u64
        }

        fn socket(&self) -> String {
            self.socket.to_string_lossy().into_owned()
        }
    }

    impl Drop for Nvim {
        fn drop(&mut self) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }

    fn parse_json(output: &Output) -> Value {
        serde_json::from_str(&stdout(output)).expect("stdout should be JSON")
    }

    fn instance_pids(list: &Value) -> Vec<u64> {
        list["instances"]
            .as_array()
            .expect("instances array")
            .iter()
            .filter_map(|instance| instance["pid"].as_u64())
            .collect()
    }

    /// With no reachable sockets, listing is a successful empty result.
    #[test]
    fn empty_discovery_exits_zero_with_an_empty_list() {
        let sandbox = Sandbox::new();
        let project = sandbox.project("empty");

        let output = sandbox.run_in(&project, &["instances", "list", "--json"]);
        assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
        let list = parse_json(&output);
        assert_eq!(list["instances"], Value::Array(Vec::new()));
        assert_eq!(list["complete"], Value::Bool(true));

        let status = sandbox.run_in(&project, &["instances", "status", "--json"]);
        assert_eq!(status.status.code(), Some(0), "{}", stderr(&status));
        let status = parse_json(&status);
        assert_eq!(status["instances"], Value::Array(Vec::new()));
    }

    /// A native socket is discovered, listed and inspected by pid, project and
    /// loaded file.
    #[test]
    fn instance_is_listed_and_inspected_by_every_selector() {
        let sandbox = Sandbox::new();
        let project = sandbox.project("demo");
        let file = project.join("src/main.rs");
        let nvim = sandbox.start_nvim("native.sock", &project, Some(&file));

        let output = sandbox.run_in(&project, &["instances", "list", "--json"]);
        assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
        let list = parse_json(&output);
        assert_eq!(instance_pids(&list), vec![nvim.pid()]);
        assert_eq!(list["instances"][0]["source"], "native");
        assert_eq!(
            list["instances"][0]["project_root"],
            project.to_string_lossy().as_ref()
        );

        let by_pid = sandbox.run_in(
            &project,
            &[
                "instances",
                "inspect",
                "--pid",
                &nvim.pid().to_string(),
                "--json",
            ],
        );
        assert_eq!(by_pid.status.code(), Some(0), "{}", stderr(&by_pid));
        let inspected = parse_json(&by_pid);
        assert_eq!(inspected["status"], "unique");
        assert_eq!(inspected["instance"]["identity"]["pid"], nvim.pid());
        assert_eq!(inspected["instance"]["target"], nvim.socket());
        let buffers = inspected["buffers"]["loaded"]
            .as_array()
            .expect("loaded buffers");
        assert!(
            buffers
                .iter()
                .any(|buffer| buffer.as_str() == Some(file.to_string_lossy().as_ref())),
            "loaded buffers should include the fixture: {buffers:?}"
        );

        let by_file = sandbox.run_in(
            &project,
            &[
                "instances",
                "inspect",
                "--project",
                project.to_string_lossy().as_ref(),
                "--file",
                "src/main.rs",
                "--json",
            ],
        );
        assert_eq!(by_file.status.code(), Some(0), "{}", stderr(&by_file));
        let inspected = parse_json(&by_file);
        assert_eq!(inspected["instance"]["target"], nvim.socket());

        let status = sandbox.run_in(&project, &["instances", "status", "--json"]);
        assert_eq!(status.status.code(), Some(0), "{}", stderr(&status));
        let status = parse_json(&status);
        assert_eq!(status["instances"][0]["reachable"], Value::Bool(true));
        assert_eq!(status["instances"][0]["pid"], nvim.pid());
    }

    /// The same loaded file in two instances is reported as ambiguous.
    #[test]
    fn duplicate_loaded_file_is_ambiguous() {
        let sandbox = Sandbox::new();
        let project = sandbox.project("demo");
        let file = project.join("src/main.rs");
        let first = sandbox.start_nvim("first.sock", &project, Some(&file));
        let second = sandbox.start_nvim("second.sock", &project, Some(&file));

        let output = sandbox.run_in(
            &project,
            &["instances", "inspect", "--file", "src/main.rs", "--json"],
        );
        assert_eq!(output.status.code(), Some(1), "ambiguous is a failure");
        assert!(stdout(&output).is_empty(), "no JSON for an ambiguity");
        let err = stderr(&output);
        assert!(err.contains("ambiguous"), "{err}");
        assert!(err.contains(&first.socket()), "{err}");
        assert!(err.contains(&second.socket()), "{err}");
    }

    /// The default scope is the caller's project; `--all` and an explicit
    /// target reach instances from another project.
    #[test]
    fn explicit_target_crosses_projects_but_default_scope_does_not() {
        let sandbox = Sandbox::new();
        let project_a = sandbox.project("alpha");
        let project_b = sandbox.project("beta");
        let nvim = sandbox.start_nvim("alpha.sock", &project_a, None);

        let scoped = sandbox.run_in(&project_b, &["instances", "list", "--json"]);
        assert_eq!(scoped.status.code(), Some(0), "{}", stderr(&scoped));
        assert!(
            instance_pids(&parse_json(&scoped)).is_empty(),
            "another project must not leak into the default scope"
        );

        let all = sandbox.run_in(&project_b, &["instances", "list", "--all", "--json"]);
        assert_eq!(all.status.code(), Some(0), "{}", stderr(&all));
        assert_eq!(instance_pids(&parse_json(&all)), vec![nvim.pid()]);

        let explicit = sandbox.run_in(
            &project_b,
            &["instances", "inspect", "--target", &nvim.socket(), "--json"],
        );
        assert_eq!(explicit.status.code(), Some(0), "{}", stderr(&explicit));
        assert_eq!(
            parse_json(&explicit)["instance"]["identity"]["pid"],
            nvim.pid()
        );
    }

    /// A pid from one project combined with another project has no match.
    #[test]
    fn conflicting_pid_and_project_report_not_found() {
        let sandbox = Sandbox::new();
        let project_a = sandbox.project("alpha");
        let project_b = sandbox.project("beta");
        let _nvim_a = sandbox.start_nvim("alpha.sock", &project_a, None);
        let nvim_b = sandbox.start_nvim("beta.sock", &project_b, None);

        let output = sandbox.run_in(
            &project_a,
            &[
                "instances",
                "inspect",
                "--pid",
                &nvim_b.pid().to_string(),
                "--project",
                project_a.to_string_lossy().as_ref(),
            ],
        );
        assert_eq!(output.status.code(), Some(1), "no match is a failure");
        let err = stderr(&output);
        assert!(err.contains("no instance matched"), "{err}");
        assert!(err.contains(&format!("pid={}", nvim_b.pid())), "{err}");
    }

    /// `inspect` requires at least one selector.
    #[test]
    fn inspect_without_a_selector_is_a_usage_error() {
        let sandbox = Sandbox::new();
        let project = sandbox.project("demo");
        let output = sandbox.run_in(&project, &["instances", "inspect"]);
        assert_eq!(output.status.code(), Some(2), "clap usage error");
        assert!(!stderr(&output).is_empty());
    }

    /// A target that has exited is not silently reported as available.
    #[test]
    fn exited_target_is_not_found() {
        let sandbox = Sandbox::new();
        let project = sandbox.project("demo");
        let mut nvim = sandbox.start_nvim("gone.sock", &project, None);
        let socket = nvim.socket();
        nvim.child.kill().expect("kill nvim");
        nvim.child.wait().expect("reap nvim");

        let output = sandbox.run_in(
            &project,
            &["instances", "inspect", "--target", &socket, "--json"],
        );
        assert_eq!(output.status.code(), Some(1), "exited target is a failure");
        let err = stderr(&output);
        assert!(err.contains("no instance matched"), "{err}");
    }

    /// Every management subcommand rejects service-only arguments instead of
    /// starting the server.
    #[test]
    fn management_subcommands_reject_service_arguments() {
        let sandbox = Sandbox::new();
        let project = sandbox.project("demo");
        for args in [
            vec!["--connect", "auto", "instances", "list"],
            vec!["--http-port", "7777", "instances", "status"],
            vec!["--log-level", "debug", "instances", "list"],
            vec!["--log-file", "/tmp/nvim-mcp-test.log", "instances", "list"],
        ] {
            let output = sandbox.run_in(&project, &args);
            assert!(!output.status.success(), "accepted: {args:?}");
            assert!(
                stderr(&output).contains("cannot be used with a management subcommand"),
                "missing explanation for {args:?}: {}",
                stderr(&output)
            );
            assert!(stdout(&output).is_empty());
        }
    }

    /// `instances` help stays reachable and lists its subcommands.
    #[test]
    fn instances_help_lists_subcommands() {
        let sandbox = Sandbox::new();
        let project = sandbox.project("demo");
        let output = sandbox.run_in(&project, &["instances", "--help"]);
        assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
        let text = stdout(&output);
        for subcommand in ["list", "inspect", "status", "watch"] {
            assert!(
                text.contains(subcommand),
                "help should list {subcommand}: {text}"
            );
        }
    }

    /// A foreground watch process: stdout lines are delivered as they arrive.
    struct WatchProcess {
        child: Child,
        rx: std::sync::mpsc::Receiver<String>,
    }

    impl WatchProcess {
        fn spawn(sandbox: &Sandbox, cwd: &Path) -> Self {
            let mut child = Command::new(BIN)
                .args(["instances", "watch", "--json", "--interval-ms", "100"])
                .current_dir(cwd)
                .env("NVIM_MCP_PLUGIN_DIR", &sandbox.plugin)
                .env("NVIM_MCP_RUNTIME_DIR", &sandbox.runtime)
                .env_remove("NVIM")
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .expect("spawn instances watch");
            let stdout = child.stdout.take().expect("watch stdout");
            let (tx, rx) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                use std::io::BufRead;
                for line in std::io::BufReader::new(stdout).lines() {
                    let Ok(line) = line else { break };
                    if tx.send(line).is_err() {
                        break;
                    }
                }
            });
            Self { child, rx }
        }

        fn next_event(&self, timeout: Duration) -> Value {
            let line = self
                .rx
                .recv_timeout(timeout)
                .unwrap_or_else(|_| panic!("no watch event within {timeout:?}"));
            serde_json::from_str(&line)
                .unwrap_or_else(|e| panic!("watch line is not JSON: {line}: {e}"))
        }
    }

    impl Drop for WatchProcess {
        fn drop(&mut self) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }

    /// Watch emits a first snapshot, then an appearance for a new instance and
    /// a departure once an instance exits, one JSON event per line.
    #[test]
    fn watch_emits_snapshot_then_appearance_and_departure() {
        let sandbox = Sandbox::new();
        let project = sandbox.project("watch");
        let mut first = sandbox.start_nvim("first.sock", &project, None);
        let watch = WatchProcess::spawn(&sandbox, &project);

        let snapshot = watch.next_event(Duration::from_secs(15));
        assert_eq!(snapshot["event"], "snapshot", "{snapshot}");
        let pids: Vec<u64> = snapshot["instances"]
            .as_array()
            .expect("instances array")
            .iter()
            .filter_map(|instance| instance["pid"].as_u64())
            .collect();
        assert!(
            pids.contains(&first.pid()),
            "the first snapshot should include the started instance: {snapshot}"
        );

        let second = sandbox.start_nvim("second.sock", &project, None);
        let appeared = loop {
            let event = watch.next_event(Duration::from_secs(15));
            if event["event"] == "appeared" && event["instance"]["pid"] == second.pid() {
                break event;
            }
        };
        assert_eq!(appeared["instance"]["pid"], second.pid());

        first.child.kill().expect("kill first nvim");
        first.child.wait().expect("reap first nvim");
        let departed = loop {
            let event = watch.next_event(Duration::from_secs(15));
            if event["event"] == "departed" && event["pid"] == first.pid() {
                break event;
            }
        };
        assert_eq!(departed["reason"], "gone", "{departed}");
    }
}
