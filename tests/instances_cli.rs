use std::process::{Command, Output};

const BIN: &str = env!("CARGO_BIN_EXE_nvim-mcp");

fn run(args: &[&str]) -> Output {
    Command::new(BIN).args(args).output().expect("run nvim-mcp")
}

fn stderr(output: &Output) -> String {
    String::from_utf8(output.stderr.clone()).unwrap()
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
