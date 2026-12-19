use tracing_test::traced_test;

use crate::neovim::{IdentityScope, NeovimClient, NeovimClientTrait, probe_identity};
use crate::test_utils::*;

// Test helper functions to reduce boilerplate

#[tokio::test]
#[traced_test]
async fn test_tcp_connection_lifecycle() {
    let port = PORT_BASE;
    let address = format!("{HOST}:{port}");

    let child = {
        let _guard = NEOVIM_TEST_MUTEX.lock().unwrap();
        drop(_guard);
        setup_neovim_instance(port).await
    };
    let _guard = NeovimProcessGuard::new(child, address.clone());
    let mut client = NeovimClient::default();

    // Test connection
    let result = client.connect_tcp(&address).await;
    assert!(result.is_ok(), "Failed to connect: {result:?}");

    // Test that we can't connect again while already connected
    let result = client.connect_tcp(&address).await;
    assert!(result.is_err(), "Should not be able to connect twice");

    // Test disconnect
    let result = client.disconnect().await;
    assert!(result.is_ok(), "Failed to disconnect: {result:?}");

    // Test that disconnect fails when not connected
    let result = client.disconnect().await;
    assert!(
        result.is_err(),
        "Should not be able to disconnect when not connected"
    );

    // Guard automatically cleans up when it goes out of scope
}

#[tokio::test]
#[traced_test]
#[cfg(any(unix, windows))]
async fn test_buffer_operations() {
    let ipc_path = generate_random_ipc_path();

    let (client, _guard) = setup_auto_connected_client_ipc(&ipc_path).await;

    // Test buffer listing
    let result = client.get_buffers().await;
    assert!(result.is_ok(), "Failed to get buffers: {result:?}");

    let buffer_info = result.unwrap();
    assert!(!buffer_info.is_empty());

    // Should have at least one buffer (the initial empty buffer)
    let first_buffer = &buffer_info[0];
    assert!(
        first_buffer.id > 0,
        "Buffer should have valid id: {first_buffer:?}"
    );
    // Line count should be reasonable (buffers typically have at least 1 line)
    assert!(
        first_buffer.line_count > 0,
        "Buffer should have at least one line: {first_buffer:?}"
    );

    // Guard automatically cleans up when it goes out of scope
}

#[tokio::test]
#[traced_test]
#[cfg(any(unix, windows))]
async fn test_lua_execution() {
    let ipc_path = generate_random_ipc_path();

    let (client, _guard) = setup_auto_connected_client_ipc(&ipc_path).await;

    // Test successful Lua execution
    let result = client.execute_lua("return 42").await;
    assert!(result.is_ok(), "Failed to execute Lua: {result:?}");

    let lua_result = result.unwrap();
    assert!(
        format!("{lua_result:?}").contains("42"),
        "Lua result should contain 42: {lua_result:?}"
    );

    // Test Lua execution with string result
    let result = client.execute_lua("return 'hello world'").await;
    assert!(result.is_ok(), "Failed to execute Lua: {result:?}");

    // Test error handling for invalid Lua
    let result = client.execute_lua("invalid lua syntax !!!").await;
    let error = result.expect_err("Should fail for invalid Lua syntax");
    assert_eq!(
        error.kind(),
        "api_error",
        "invalid Lua must be classified as api_error: {error}"
    );

    // Test error handling for empty code
    let result = client.execute_lua("").await;
    assert!(result.is_err(), "Should fail for empty Lua code");

    // Guard automatically cleans up when it goes out of scope
}

#[tokio::test]
#[traced_test]
#[cfg(any(unix, windows))]
async fn test_error_handling() {
    #[cfg(unix)]
    use tokio::net::UnixStream;
    #[cfg(windows)]
    use tokio::net::windows::named_pipe::NamedPipeClient;
    #[cfg(unix)]
    let client = NeovimClient::<UnixStream>::default();
    #[cfg(windows)]
    let client = NeovimClient::<NamedPipeClient>::new();

    // Test operations without connection
    let result = client.get_buffers().await;
    assert!(
        result.is_err(),
        "get_buffers should fail when not connected"
    );

    let result = client.execute_lua("return 1").await;
    assert!(
        result.is_err(),
        "execute_lua should fail when not connected"
    );

    let result = client.disconnect().await;
    assert!(result.is_err(), "disconnect should fail when not connected");
}

#[tokio::test]
#[traced_test]
#[cfg(any(unix, windows))]
async fn test_connection_constraint() {
    let ipc_path = generate_random_ipc_path();

    // Start neovim instance but don't auto-connect - we need to test manual connection behavior
    let child = setup_neovim_instance_ipc(&ipc_path).await;
    let _guard = NeovimIpcGuard::new(child, ipc_path.clone());
    let mut client = NeovimClient::default();

    // Connect to instance
    let result = client.connect_path(&ipc_path).await;
    assert!(result.is_ok(), "Failed to connect to instance");

    // Try to connect again (should fail)
    let result = client.connect_path(&ipc_path).await;
    assert!(result.is_err(), "Should not be able to connect twice");

    // Disconnect and then connect again (should work)
    let result = client.disconnect().await;
    assert!(result.is_ok(), "Failed to disconnect from instance");

    let result = client.connect_path(&ipc_path).await;
    assert!(result.is_ok(), "Failed to reconnect after disconnect");

    // Guard automatically cleans up when it goes out of scope
}

// =============================================================================
// Bounded RPC and JSON results (U1)
// =============================================================================

#[tokio::test]
#[traced_test]
#[cfg(any(unix, windows))]
async fn test_execute_lua_with_args_keeps_old_format_and_adds_json() {
    use crate::server::lua_tools::convert_nvim_value_to_json;

    let ipc_path = generate_random_ipc_path();
    let (client, _guard) = setup_auto_connected_client_ipc(&ipc_path).await;

    // The same nested table through the old format and through JSON.
    let code = "return { a = 1, b = { 'x', true }, c = { d = 2.5 } }";
    let old = client.execute_lua(code).await.unwrap();
    let new = client
        .execute_lua_with_args(
            "local p = vim.json.decode(...) return { a = 1, b = { 'x', true }, c = { d = 2.5 }, from_arg = p.v }",
            vec![rmpv::Value::from(r#"{"v":"arg"}"#)],
        )
        .await
        .unwrap();
    let json = convert_nvim_value_to_json(new).unwrap();
    assert_eq!(
        json,
        serde_json::json!({"a": 1, "b": ["x", true], "c": {"d": 2.5}, "from_arg": "arg"})
    );
    // The old callers still receive the Debug rendering of the RPC value.
    let rendered = format!("{:?}", old);
    assert!(rendered.starts_with("Map("), "{rendered}");
}

#[tokio::test]
#[traced_test]
#[cfg(any(unix, windows))]
async fn test_execute_lua_args_arrive_verbatim_and_errors_are_distinguishable() {
    use crate::server::lua_tools::convert_nvim_value_to_json;

    let ipc_path = generate_random_ipc_path();
    let (client, _guard) = setup_auto_connected_client_ipc(&ipc_path).await;

    let arg = "line1\n\"quoted\" \\ backslash";
    let echoed = client
        .execute_lua_with_args("return ...", vec![rmpv::Value::from(arg)])
        .await
        .unwrap();
    assert_eq!(echoed.as_str(), Some(arg));

    // An empty return and a conversion failure are different outcomes.
    let empty = client
        .execute_lua_with_args("return", Vec::new())
        .await
        .unwrap();
    assert!(empty.is_nil());
    assert_eq!(
        convert_nvim_value_to_json(empty).unwrap(),
        serde_json::Value::Null
    );

    let bad = client
        .execute_lua_with_args("return string.char(255)", Vec::new())
        .await
        .unwrap();
    let error = convert_nvim_value_to_json(bad).unwrap_err();
    assert!(
        error.to_string().contains("Invalid UTF-8 string"),
        "{error}"
    );

    let lua_error = client
        .execute_lua_with_args("error('boom')", Vec::new())
        .await
        .unwrap_err();
    assert!(matches!(lua_error, crate::neovim::NeovimError::Api(_)));
}

#[tokio::test]
#[traced_test]
#[cfg(any(unix, windows))]
async fn test_probe_identity_reads_pid_cwd_and_version() {
    use std::time::Duration;

    let ipc_path = generate_random_ipc_path();
    let child = setup_neovim_instance_ipc(&ipc_path).await;
    let expected_pid = child.id();
    let _guard = NeovimIpcGuard::new(child, ipc_path.clone());

    let mut client = NeovimClient::default();
    client.connect_path(&ipc_path).await.unwrap();

    let identity = probe_identity(&client, IdentityScope::Local, Duration::from_secs(3))
        .await
        .unwrap();

    assert_eq!(identity.scope, IdentityScope::Local);
    assert_eq!(
        identity.pid,
        Some(u64::from(expected_pid)),
        "reported PID must match the spawned Neovim process"
    );
    assert!(
        identity.cwd.is_some(),
        "identity probe should read the working directory"
    );
    assert!(
        identity.version.is_some(),
        "identity probe should read the Neovim version"
    );
}

#[tokio::test]
#[traced_test]
#[cfg(any(unix, windows))]
async fn test_same_instance_detected_across_two_channels() {
    use std::time::Duration;

    let ipc_path = generate_random_ipc_path();
    let child = setup_neovim_instance_ipc(&ipc_path).await;
    let _guard = NeovimIpcGuard::new(child, ipc_path.clone());

    let mut client_a = NeovimClient::default();
    client_a.connect_path(&ipc_path).await.unwrap();
    let mut client_b = NeovimClient::default();
    client_b.connect_path(&ipc_path).await.unwrap();

    let identity_a = probe_identity(&client_a, IdentityScope::Local, Duration::from_secs(3))
        .await
        .unwrap();
    let identity_b = probe_identity(&client_b, IdentityScope::Local, Duration::from_secs(3))
        .await
        .unwrap();

    assert!(
        identity_a.is_same_instance(&identity_b),
        "two channels to the same socket describe the same instance"
    );
}

#[tokio::test]
#[traced_test]
#[cfg(any(unix, windows))]
async fn test_bounded_lua_timeout_does_not_leak_into_next_call() {
    use std::time::Duration;

    let ipc_a = generate_random_ipc_path();
    let ipc_b = generate_random_ipc_path();
    let (client_a, _guard_a) = setup_auto_connected_client_ipc(&ipc_a).await;
    let (client_b, _guard_b) = setup_auto_connected_client_ipc(&ipc_b).await;

    let slow = client_a
        .execute_lua_bounded(
            "vim.wait(600, function() return false end) return 'slow'",
            Vec::new(),
            Duration::from_millis(100),
        )
        .await;
    assert!(
        matches!(slow, Err(crate::neovim::NeovimError::Timeout(_))),
        "{slow:?}"
    );

    // Another connection stays usable while the first call is still running.
    let other = client_b.execute_lua("return 'other'").await.unwrap();
    assert_eq!(other.as_str(), Some("other"));

    // The late answer of the timed-out call is not delivered to the next call.
    let next = client_a
        .execute_lua_with_args("return ...", vec![rmpv::Value::from("next")])
        .await
        .unwrap();
    assert_eq!(next.as_str(), Some("next"));
    let again = client_a.execute_lua("return 'again'").await.unwrap();
    assert_eq!(again.as_str(), Some("again"));
}

// =============================================================================
// RPC behavior characterization (nvim-rs upgrade U1)
// =============================================================================

#[tokio::test]
#[traced_test]
#[cfg(any(unix, windows))]
async fn test_concurrent_requests_each_receive_their_own_result() {
    use std::time::Duration;
    use tokio::sync::Barrier;
    use tokio::time::timeout;

    let ipc_path = generate_random_ipc_path();
    let (client, _guard) = setup_auto_connected_client_ipc(&ipc_path).await;

    let count = 8usize;
    let barrier = std::sync::Arc::new(Barrier::new(count + 1));
    let mut handles = Vec::with_capacity(count);
    for index in 0..count {
        let client = client.clone();
        let barrier = std::sync::Arc::clone(&barrier);
        handles.push(tokio::spawn(async move {
            barrier.wait().await;
            let marker = format!("marker-{index}");
            let delay = ((index % 4) as u64) * 5;
            let code = format!("vim.wait({delay}, function() return false end); return {marker:?}");
            let result = client.execute_lua(&code).await;
            (index, marker, result)
        }));
    }
    barrier.wait().await;

    let results = timeout(Duration::from_secs(10), async {
        let mut results = Vec::with_capacity(count);
        for handle in handles {
            results.push(handle.await.expect("request task must not panic"));
        }
        results
    })
    .await
    .expect("concurrent requests must finish within a bounded wait");

    assert_eq!(results.len(), count);
    for (index, marker, result) in results {
        let value = result.unwrap_or_else(|error| panic!("request {index} failed: {error}"));
        assert_eq!(
            value.as_str(),
            Some(marker.as_str()),
            "request {index} must receive its own answer, not another request's"
        );
    }
}

#[tokio::test]
#[traced_test]
#[cfg(any(unix, windows))]
async fn test_pending_requests_end_when_peer_closes_and_other_connection_survives() {
    use std::time::Duration;
    use tokio::time::timeout;

    let ipc_a = generate_random_ipc_path();
    let ipc_b = generate_random_ipc_path();
    let (client_b, _guard_b) = setup_auto_connected_client_ipc(&ipc_b).await;

    let child_a = setup_neovim_instance_ipc(&ipc_a).await;
    let mut guard_a = NeovimIpcGuard::new(child_a, ipc_a.clone());
    let mut client_a = NeovimClient::default();
    client_a
        .connect_path(&ipc_a)
        .await
        .expect("connect to instance A");

    let client_channel = client_a.channel_id().expect("channel id");
    let mut events = client_a.subscribe_events().expect("event receiver");

    // Each call signals entry into its blocking wait with an event, so the
    // test never depends on a fixed sleep to know the request was sent.
    let blocking_code = |tag: &str| {
        format!(
            "vim.rpcnotify({client_channel}, 'nvim_mcp_event:rpc_started', '{tag}'); \
             vim.wait(60000, function() return false end); return {tag:?}"
        )
    };

    let call_one = {
        let client = client_a.clone();
        let code = blocking_code("one");
        tokio::spawn(async move { client.execute_lua(&code).await })
    };
    let call_two = {
        let client = client_a.clone();
        let code = blocking_code("two");
        tokio::spawn(async move { client.execute_lua(&code).await })
    };

    for expected in ["one", "two"] {
        timeout(Duration::from_secs(5), async {
            loop {
                let event = events.recv().await.expect("event channel open");
                if event.name == "nvim_mcp_event:rpc_started"
                    && event.args.first().and_then(|arg| arg.as_str()) == Some(expected)
                {
                    return;
                }
            }
        })
        .await
        .unwrap_or_else(|_| panic!("blocking call '{expected}' was not observed as started"));
    }

    // Closing the peer must wake every pending caller with the existing
    // connection_lost classification, not leave them hanging.
    guard_a.kill().expect("kill peer A");
    let (result_one, result_two) = timeout(Duration::from_secs(5), async {
        (
            call_one.await.expect("call one task"),
            call_two.await.expect("call two task"),
        )
    })
    .await
    .expect("pending calls must end after the peer closes");

    for (label, result) in [("one", result_one), ("two", result_two)] {
        let error = result.expect_err("pending call must fail when peer closes");
        assert_eq!(
            error.kind(),
            "connection_lost",
            "call {label} must report connection_lost: {error}"
        );
    }

    // Another connection remains fully usable.
    let other = timeout(
        Duration::from_secs(5),
        client_b.execute_lua("return 'still-alive'"),
    )
    .await
    .expect("other connection answers within a bounded wait")
    .expect("other connection still works");
    assert_eq!(other.as_str(), Some("still-alive"));
}

#[tokio::test]
#[traced_test]
#[cfg(any(unix, windows))]
async fn test_timed_out_side_effect_call_runs_at_most_once() {
    use std::time::Duration;

    let ipc_path = generate_random_ipc_path();
    let (client, _guard) = setup_auto_connected_client_ipc(&ipc_path).await;

    client
        .execute_lua("vim.g.nvim_mcp_side_effect_count = 0")
        .await
        .unwrap();
    let client_channel = client.channel_id().expect("channel id");
    let mut events = client.subscribe_events().expect("event receiver");

    let timed_out = client
        .execute_lua_bounded(
            &format!(
                "vim.wait(200, function() return false end); \
                 vim.g.nvim_mcp_side_effect_count = vim.g.nvim_mcp_side_effect_count + 1; \
                 vim.rpcnotify({client_channel}, 'nvim_mcp_event:side_effect_done'); \
                 return vim.g.nvim_mcp_side_effect_count"
            ),
            Vec::new(),
            Duration::from_millis(50),
        )
        .await;
    let error = timed_out.expect_err("bounded call must time out before side effect finishes");
    assert_eq!(error.kind(), "timeout", "{error}");

    // Wait for the in-flight Lua call to actually finish (a target-side event
    // signals the side effect), then check the counter over the same
    // connection: the timeout must not kill the connection and the client
    // must not have replayed the call.
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let event = events.recv().await.expect("event channel open");
            if event.name == "nvim_mcp_event:side_effect_done" {
                return;
            }
        }
    })
    .await
    .expect("side-effect Lua call must finish within a bounded wait");

    let count = client
        .execute_lua("return vim.g.nvim_mcp_side_effect_count")
        .await
        .expect("target remains usable after timeout");
    assert_eq!(
        count.as_i64(),
        Some(1),
        "side effect must run exactly once despite the local timeout: {count:?}"
    );
}

// =============================================================================
// Adapter behavior after upgrade (U2)
// =============================================================================

#[tokio::test]
#[traced_test]
#[cfg(any(unix, windows))]
async fn test_reverse_rpc_ping_returns_pong_and_unknown_returns_nil() {
    let ipc_path = generate_random_ipc_path();
    let (client, _guard) = setup_auto_connected_client_ipc(&ipc_path).await;
    let client_channel = client.channel_id().expect("channel id");

    let pong = client
        .execute_lua(&format!("return vim.rpcrequest({client_channel}, 'ping')"))
        .await
        .expect("ping request from Neovim must succeed");
    assert_eq!(pong.as_str(), Some("pong"));

    let unknown = client
        .execute_lua(&format!(
            "return vim.rpcrequest({client_channel}, 'unknown_method')"
        ))
        .await
        .expect("unknown reverse request must return Nil");
    assert!(
        unknown.is_nil(),
        "unknown request must return Nil: {unknown:?}"
    );
}

#[tokio::test]
#[traced_test]
#[cfg(any(unix, windows))]
async fn test_disconnected_channel_reports_connection_lost_and_reconnect_is_fresh() {
    use std::time::Duration;
    use tokio::time::{sleep, timeout};

    let ipc_path = generate_random_ipc_path();
    let child = setup_neovim_instance_ipc(&ipc_path).await;
    let mut guard = NeovimIpcGuard::new(child, ipc_path.clone());
    let mut client = NeovimClient::default();
    client
        .connect_path(&ipc_path)
        .await
        .expect("connect to first instance");
    client
        .execute_lua("vim.g.nvim_mcp_reconnect_marker = 'old'")
        .await
        .unwrap();

    // Leave one request pending, then close the peer: the loop ends and the
    // caller gets the existing connection_lost classification.
    let pending = {
        let client = client.clone();
        tokio::spawn(async move {
            client
                .execute_lua("vim.wait(60000, function() return false end); return 'late'")
                .await
        })
    };
    tokio::time::sleep(Duration::from_millis(50)).await;
    guard.kill().expect("close peer");
    let pending_result = timeout(Duration::from_secs(5), pending)
        .await
        .expect("pending call ends after peer close")
        .expect("pending task");
    let pending_error = pending_result.expect_err("pending call must fail after peer close");
    assert_eq!(pending_error.kind(), "connection_lost", "{pending_error}");
    timeout(Duration::from_secs(5), async {
        while client.is_alive() {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("io loop must be observed as finished");

    let closed_error = client
        .execute_lua("return 'after-close'")
        .await
        .expect_err("closed loop must reject new calls");
    assert_eq!(closed_error.kind(), "connection_lost", "{closed_error}");

    client.disconnect().await.expect("clear dead binding");
    let ipc_new = generate_random_ipc_path();
    let child_new = setup_neovim_instance_ipc(&ipc_new).await;
    let _guard_new = NeovimIpcGuard::new(child_new, ipc_new.clone());
    client
        .connect_path(&ipc_new)
        .await
        .expect("reconnect to fresh instance");
    let marker = client
        .execute_lua("return vim.g.nvim_mcp_reconnect_marker == nil and 'fresh' or 'stale'")
        .await
        .expect("fresh request succeeds");
    assert_eq!(
        marker.as_str(),
        Some("fresh"),
        "reconnected client must not observe old instance state: {marker:?}"
    );
}

// ---- Discovery (U4) ----

/// Spawn a headless Neovim at `socket` with extra environment variables.
#[cfg(unix)]
#[allow(dead_code)]
async fn spawn_nvim_with_env(socket: &std::path::Path, envs: &[(&str, &str)]) -> NeovimIpcGuard {
    use std::time::{Duration, Instant};

    let mut command = std::process::Command::new(nvim_path());
    command
        .args(["-n", "-i", "NONE", "-u", "NONE", "--headless", "--listen"])
        .arg(socket);
    for (key, value) in envs {
        command.env(key, value);
    }
    let mut child = command.spawn().expect("start nvim");

    let started = Instant::now();
    loop {
        if tokio::net::UnixStream::connect(socket).await.is_ok() {
            break;
        }
        if started.elapsed() >= Duration::from_secs(10) {
            let _ = child.kill();
            panic!("nvim did not listen on {}", socket.display());
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    NeovimIpcGuard::new(child, socket.to_string_lossy().into_owned())
}

#[cfg(unix)]
fn current_project_root() -> String {
    let cwd = std::env::current_dir().expect("cwd");
    crate::neovim::discovery::resolve_project_root(&cwd.to_string_lossy())
}

#[cfg(unix)]
#[tokio::test]
#[traced_test]
async fn test_discovery_finds_native_runtime_socket_without_plugin() {
    use crate::neovim::discovery::{DiscoveryOptions, DiscoverySource, discover_instances};

    let base = tempfile::tempdir().unwrap();
    let runtime = base.path().join("runtime");
    let plugin = base.path().join("plugin");
    std::fs::create_dir_all(&runtime).unwrap();
    std::fs::create_dir_all(&plugin).unwrap();

    let socket = runtime.join("nvim.4242.0");
    let _guard = setup_test_neovim_instance(&socket.to_string_lossy())
        .await
        .expect("start nvim");

    let options = DiscoveryOptions {
        plugin_dirs: Some(vec![plugin]),
        runtime_dirs: Some(vec![runtime]),
        project_root: Some(current_project_root()),
        ..Default::default()
    };
    let report = discover_instances(&options).await;
    let found = report
        .instances
        .iter()
        .find(|instance| instance.target == socket.to_string_lossy())
        .unwrap_or_else(|| panic!("native socket not discovered: {report:?}"));

    assert_eq!(found.source, DiscoverySource::Native);
    assert!(found.identity.pid.is_some(), "local PID is trustworthy");
    assert!(
        found.identity.version.is_some(),
        "the version string is captured for compatibility checks"
    );

    // A different workspace must not claim this instance.
    let other = base.path().join("other-project");
    std::fs::create_dir_all(&other).unwrap();
    let switched = discover_instances(&DiscoveryOptions {
        project_root: Some(other.to_string_lossy().into_owned()),
        ..options
    })
    .await;
    assert!(
        !switched
            .instances
            .iter()
            .any(|instance| instance.target == socket.to_string_lossy()),
        "an instance is attributed to its live working directory"
    );
}

#[cfg(unix)]
#[tokio::test]
#[traced_test]
async fn test_discovery_deduplicates_plugin_and_native_addresses() {
    use crate::neovim::discovery::{DiscoveryOptions, discover_instances};

    let base = tempfile::tempdir().unwrap();
    let runtime = base.path().join("runtime");
    let plugin = base.path().join("plugin");
    std::fs::create_dir_all(&runtime).unwrap();
    std::fs::create_dir_all(&plugin).unwrap();

    let native = runtime.join("nvim.777.0");
    let _guard = setup_test_neovim_instance(&native.to_string_lossy())
        .await
        .expect("start nvim");
    // A second filesystem entry for the same socket inode: both addresses
    // reach the same process, so discovery must collapse them.
    let aliased = plugin.join("nvim-mcp.alias.777.sock");
    std::fs::hard_link(&native, &aliased).expect("hard link a socket");

    let report = discover_instances(&DiscoveryOptions {
        plugin_dirs: Some(vec![plugin]),
        runtime_dirs: Some(vec![runtime]),
        project_root: Some(current_project_root()),
        ..Default::default()
    })
    .await;

    let matching: Vec<_> = report
        .instances
        .iter()
        .filter(|instance| {
            instance.target == native.to_string_lossy()
                || instance.target == aliased.to_string_lossy()
        })
        .collect();
    assert_eq!(
        matching.len(),
        1,
        "one process behind two addresses is one instance: {report:?}"
    );
}

#[cfg(unix)]
#[tokio::test]
#[traced_test]
async fn test_discovery_excludes_sandbox_paths() {
    use crate::neovim::discovery::{DiscoveryOptions, discover_instances};

    let base = tempfile::tempdir().unwrap();
    let sandbox = base.path().join("nvim-mcp-dbg-abc");
    std::fs::create_dir_all(&sandbox).unwrap();
    let socket = sandbox.join("rpc.sock");
    let _guard = setup_test_neovim_instance(&socket.to_string_lossy())
        .await
        .expect("start nvim");

    let report = discover_instances(&DiscoveryOptions {
        explicit: vec![socket.to_string_lossy().into_owned()],
        plugin_dirs: Some(Vec::new()),
        runtime_dirs: Some(Vec::new()),
        all_projects: true,
        ..Default::default()
    })
    .await;

    assert!(
        report.instances.is_empty(),
        "debug sandboxes are never reported: {report:?}"
    );
}

#[cfg(target_os = "linux")]
#[tokio::test]
#[traced_test]
async fn test_discovery_excludes_processes_with_disable_env() {
    use crate::neovim::discovery::{DISABLE_ENV, DiscoveryOptions, discover_instances};

    let base = tempfile::tempdir().unwrap();
    let socket = base.path().join("normal.sock");
    let _guard = spawn_nvim_with_env(&socket, &[(DISABLE_ENV, "1")]).await;

    let report = discover_instances(&DiscoveryOptions {
        explicit: vec![socket.to_string_lossy().into_owned()],
        plugin_dirs: Some(Vec::new()),
        runtime_dirs: Some(Vec::new()),
        all_projects: true,
        ..Default::default()
    })
    .await;

    assert!(
        report.instances.is_empty(),
        "a process that advertises {DISABLE_ENV} is a sandbox: {report:?}"
    );
}

// ---- Document expectations (U7) ----

async fn open_scratch_file<C: NeovimClientTrait>(client: &C, path: &std::path::Path) {
    let lua_path = serde_json::to_string(&path.to_string_lossy()).unwrap();
    client
        .execute_lua(&format!("vim.cmd.edit(vim.fn.fnameescape({lua_path}))"))
        .await
        .unwrap();
}

async fn current_buffer<C: NeovimClientTrait>(client: &C) -> u64 {
    client
        .execute_lua("return vim.api.nvim_get_current_buf()")
        .await
        .unwrap()
        .as_i64()
        .unwrap() as u64
}

async fn current_tick<C: NeovimClientTrait>(client: &C) -> i64 {
    client
        .execute_lua("return vim.api.nvim_buf_get_changedtick(vim.api.nvim_get_current_buf())")
        .await
        .unwrap()
        .as_i64()
        .unwrap()
}

#[tokio::test]
#[traced_test]
#[cfg(any(unix, windows))]
async fn test_navigate_checked_refuses_changed_context() {
    use crate::neovim::{DocumentExpectation, DocumentIdentifier, Position};

    let base = tempfile::tempdir().unwrap();
    let path = base.path().join("nav.txt");
    std::fs::write(&path, "one\ntwo\n").unwrap();

    let ipc_path = generate_random_ipc_path();
    let (client, _guard) = setup_auto_connected_client_ipc(&ipc_path).await;
    open_scratch_file(&client, &path).await;

    let buffer = current_buffer(&client).await;
    let tick = current_tick(&client).await;
    let position = Position {
        line: 1,
        character: 0,
    };

    // The exact context the caller observed is accepted.
    client
        .navigate_checked(
            DocumentIdentifier::BufferId(buffer),
            position.clone(),
            Some(DocumentExpectation {
                buffer_id: Some(buffer),
                path: Some(path.to_string_lossy().into_owned()),
                changedtick: Some(tick),
            }),
        )
        .await
        .expect("unchanged context navigates");

    // A buffer edit invalidates the observed tick.
    client
        .execute_lua("vim.api.nvim_buf_set_lines(0, 0, -1, false, { 'changed' })")
        .await
        .unwrap();
    let error = client
        .navigate_checked(
            DocumentIdentifier::BufferId(buffer),
            position.clone(),
            Some(DocumentExpectation {
                buffer_id: Some(buffer),
                path: None,
                changedtick: Some(tick),
            }),
        )
        .await
        .expect_err("changedtick drift is refused");
    assert!(
        matches!(&error, crate::neovim::NeovimError::Api(message) if message.starts_with("context_changed:")),
        "{error:?}"
    );

    // Plain navigate keeps working without an expectation.
    client
        .navigate(
            DocumentIdentifier::BufferId(buffer),
            Position {
                line: 0,
                character: 0,
            },
        )
        .await
        .expect("navigate without expectation still works");
}

async fn visible_state<C: NeovimClientTrait>(client: &C) -> serde_json::Value {
    let raw = client
        .execute_lua(
            r#"return vim.json.encode({
                win = vim.api.nvim_get_current_win(),
                buf = vim.api.nvim_get_current_buf(),
                cursor = vim.api.nvim_win_get_cursor(0),
                wins = #vim.api.nvim_tabpage_list_wins(0),
            })"#,
        )
        .await
        .unwrap();
    serde_json::from_str(raw.as_str().unwrap()).unwrap()
}

#[tokio::test]
#[traced_test]
#[cfg(any(unix, windows))]
async fn test_navigate_validation_never_changes_visible_state() {
    use crate::neovim::{DocumentExpectation, DocumentIdentifier, NavigateOptions, Position};

    let base = tempfile::tempdir().unwrap();
    let path_a = base.path().join("a.txt");
    let path_b = base.path().join("b.txt");
    std::fs::write(&path_a, "abc\n中文\nthree\n").unwrap();
    std::fs::write(&path_b, "one\ntwo\n").unwrap();

    let ipc_path = generate_random_ipc_path();
    let (client, _guard) = setup_auto_connected_client_ipc(&ipc_path).await;
    open_scratch_file(&client, &path_a).await;
    client
        .execute_lua("vim.api.nvim_win_set_cursor(0, { 2, 0 })")
        .await
        .unwrap();
    let before = visible_state(&client).await;
    let show = NavigateOptions {
        mode: Some("show".to_string()),
        force_split: false,
        center: false,
    };

    // Out-of-range line.
    let error = client
        .navigate_with_options(
            DocumentIdentifier::AbsolutePath(path_b.clone()),
            Position {
                line: 99,
                character: 0,
            },
            None,
            show.clone(),
        )
        .await
        .expect_err("out of range line must fail");
    assert!(
        matches!(&error, crate::neovim::NeovimError::Api(m) if m.starts_with("invalid_params:")),
        "{error:?}"
    );
    assert_eq!(visible_state(&client).await, before);

    // A column inside a multibyte character.
    let error = client
        .navigate_with_options(
            DocumentIdentifier::AbsolutePath(path_a.clone()),
            Position {
                line: 1,
                character: 1,
            },
            None,
            show.clone(),
        )
        .await
        .expect_err("column inside multibyte character must fail");
    assert!(
        matches!(&error, crate::neovim::NeovimError::Api(m) if m.starts_with("invalid_params:")),
        "{error:?}"
    );
    assert_eq!(visible_state(&client).await, before);

    // A mismatched expectation must not load or show the other file.
    let error = client
        .navigate_with_options(
            DocumentIdentifier::AbsolutePath(path_b.clone()),
            Position {
                line: 0,
                character: 0,
            },
            Some(DocumentExpectation {
                buffer_id: Some(before["buf"].as_u64().unwrap()),
                path: None,
                changedtick: None,
            }),
            show.clone(),
        )
        .await
        .expect_err("mismatched expectation must refuse");
    assert!(
        matches!(&error, crate::neovim::NeovimError::Api(m) if m.starts_with("context_changed:")),
        "{error:?}"
    );
    assert_eq!(visible_state(&client).await, before);

    // Unreadable target.
    let missing = base.path().join("missing.txt");
    let error = client
        .navigate_with_options(
            DocumentIdentifier::AbsolutePath(missing),
            Position {
                line: 0,
                character: 0,
            },
            None,
            show,
        )
        .await
        .expect_err("missing file must fail");
    assert!(
        matches!(&error, crate::neovim::NeovimError::Api(m) if m.starts_with("invalid_target:")),
        "{error:?}"
    );
    assert_eq!(visible_state(&client).await, before);
}

#[tokio::test]
#[traced_test]
#[cfg(any(unix, windows))]
async fn test_navigate_show_reuses_windows_and_preserves_focus() {
    use crate::neovim::{DocumentIdentifier, NavigateOptions, Position};

    let base = tempfile::tempdir().unwrap();
    let path = base.path().join("show.txt");
    std::fs::write(&path, "line0\nline1\nline2\nline3\nline4\n").unwrap();
    let alias_dir = tempfile::tempdir().unwrap();
    let alias = alias_dir.path().join("alias-show.txt");
    #[cfg(unix)]
    std::os::unix::fs::symlink(&path, &alias).unwrap();

    let ipc_path = generate_random_ipc_path();
    let (client, _guard) = setup_auto_connected_client_ipc(&ipc_path).await;

    // Replace the initial window's buffer with a terminal-like non-file buffer.
    let setup = client
        .execute_lua(
            r#"local tb = vim.api.nvim_create_buf(true, false)
               vim.api.nvim_win_set_buf(0, tb)
               vim.fn.termopen({ 'sh', '-c', 'sleep 5' })
               return vim.json.encode({ win = vim.api.nvim_get_current_win(), buf = tb })"#,
        )
        .await
        .unwrap();
    let setup: serde_json::Value = serde_json::from_str(setup.as_str().unwrap()).unwrap();
    let terminal_win = setup["win"].as_u64().unwrap();
    let terminal_buf = setup["buf"].as_u64().unwrap();

    let options = NavigateOptions {
        mode: Some("show".to_string()),
        force_split: true,
        center: true,
    };
    let result = client
        .navigate_with_options(
            DocumentIdentifier::AbsolutePath(path.clone()),
            Position {
                line: 4,
                character: 0,
            },
            None,
            options.clone(),
        )
        .await
        .expect("show navigation succeeds");
    assert_eq!(result.focus_preserved, Some(true));
    assert_eq!(result.created_window, Some(true));
    assert_eq!(result.reused_window, Some(false));
    assert_eq!(result.centered, Some(true));
    assert_eq!(result.line, 4);
    let state = visible_state(&client).await;
    assert_eq!(state["win"].as_u64().unwrap(), terminal_win);
    assert_eq!(state["buf"].as_u64().unwrap(), terminal_buf);
    assert_eq!(state["wins"].as_u64().unwrap(), 2);
    let target_win = result.window_id.unwrap();

    // A second show request reuses the target window and does not add splits.
    let second = client
        .navigate_with_options(
            DocumentIdentifier::AbsolutePath(alias.clone()),
            Position {
                line: 2,
                character: 0,
            },
            None,
            NavigateOptions {
                mode: Some("show".to_string()),
                force_split: false,
                center: false,
            },
        )
        .await
        .expect("reuse succeeds");
    assert_eq!(second.reused_window, Some(true));
    assert_eq!(second.created_window, Some(false));
    assert_eq!(second.window_id, Some(target_win));
    let state = visible_state(&client).await;
    assert_eq!(state["win"].as_u64().unwrap(), terminal_win);
    assert_eq!(state["wins"].as_u64().unwrap(), 2);

    // Legacy switch mode still changes the current window to the target.
    let legacy = client
        .navigate(
            DocumentIdentifier::AbsolutePath(path),
            Position {
                line: 1,
                character: 0,
            },
        )
        .await
        .expect("legacy navigate works");
    assert_eq!(legacy.line, 1);
    let state = visible_state(&client).await;
    assert_eq!(state["buf"].as_u64().unwrap(), legacy.buffer_id.unwrap());
    assert_eq!(state["win"].as_u64().unwrap(), terminal_win);
}

#[tokio::test]
#[traced_test]
#[cfg(any(unix, windows))]
async fn test_navigate_stops_when_load_callback_changes_target() {
    use crate::neovim::{DocumentIdentifier, NavigateOptions, Position};

    let base = tempfile::tempdir().unwrap();
    let path = base.path().join("shrunk.shrink");
    std::fs::write(&path, "a\nb\nc\n").unwrap();

    let ipc_path = generate_random_ipc_path();
    let (client, _guard) = setup_auto_connected_client_ipc(&ipc_path).await;
    client
        .execute_lua(
            r#"vim.api.nvim_create_autocmd('BufReadPost', {
                 pattern = '*.shrink',
                 command = 'silent! call setline(1, ["only"]) | silent! call deletebufline("%", 2, "$")',
               })"#,
        )
        .await
        .unwrap();
    let before = visible_state(&client).await;
    let error = client
        .navigate_with_options(
            DocumentIdentifier::AbsolutePath(path),
            Position {
                line: 2,
                character: 0,
            },
            None,
            NavigateOptions {
                mode: Some("show".to_string()),
                force_split: false,
                center: false,
            },
        )
        .await
        .expect_err("callback-shrunk target must not display");
    assert!(
        matches!(&error, crate::neovim::NeovimError::Api(m) if m.starts_with("invalid_params:")),
        "{error:?}"
    );
    assert_eq!(visible_state(&client).await, before);
}

#[tokio::test]
#[traced_test]
#[cfg(any(unix, windows))]
async fn test_context_snapshot_is_single_call_live_and_versioned() {
    use crate::neovim::DocumentExpectation;

    let base = tempfile::tempdir().unwrap();
    let path = base.path().join("context-live.txt");
    let original = "disk line\n";
    std::fs::write(&path, original).unwrap();
    let ipc_path = generate_random_ipc_path();
    let (client, _guard) = setup_auto_connected_client_ipc(&ipc_path).await;
    open_scratch_file(&client, &path).await;
    client
        .execute_lua("vim.api.nvim_buf_set_lines(0, 0, -1, false, { 'unsaved 中文' })")
        .await
        .unwrap();

    // One target-side call returns the versioned snapshot.
    let params = serde_json::json!({
        "include_text": true,
        "max_lines": 1,
        "max_bytes": 1024
    });
    let raw = client
        .execute_lua_with_args(
            include_str!("lua/context.lua"),
            vec![rmpv::Value::from(params.to_string())],
        )
        .await
        .unwrap();
    let envelope: serde_json::Value = serde_json::from_str(raw.as_str().unwrap()).unwrap();
    assert_eq!(envelope["ok"], true, "{envelope}");
    let snapshot = &envelope["result"];
    assert_eq!(snapshot["buffer"]["modified"], true);
    assert_eq!(snapshot["text"]["included"], true);
    assert_eq!(snapshot["text"]["text"], "unsaved 中文");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), original);

    // The returned expected object directly guards a follow-up read.
    let expected: DocumentExpectation =
        serde_json::from_value(snapshot["expected"].clone()).unwrap();
    let content = client
        .read_document_checked(
            crate::neovim::DocumentIdentifier::BufferId(snapshot["buffer"]["id"].as_u64().unwrap()),
            0,
            -1,
            Some(expected.clone()),
        )
        .await
        .unwrap();
    assert_eq!(content, "unsaved 中文");

    // Editing after the snapshot makes the same guard fail clearly.
    client
        .execute_lua("vim.api.nvim_buf_set_lines(0, 0, 1, false, { 'changed' })")
        .await
        .unwrap();
    let error = client
        .read_document_checked(
            crate::neovim::DocumentIdentifier::BufferId(snapshot["buffer"]["id"].as_u64().unwrap()),
            0,
            -1,
            Some(expected),
        )
        .await
        .expect_err("old snapshot version must be rejected");
    assert!(
        matches!(&error, crate::neovim::NeovimError::Api(message) if message.starts_with("context_changed:")),
        "{error:?}"
    );
}

async fn execute_lua_envelope<C: NeovimClientTrait>(
    client: &C,
    code: &str,
    params: serde_json::Value,
) -> serde_json::Value {
    let raw = client
        .execute_lua_with_args(code, vec![rmpv::Value::from(params.to_string())])
        .await
        .unwrap();
    serde_json::from_str(raw.as_str().unwrap()).unwrap()
}

async fn sync_with_marks<C: NeovimClientTrait>(
    client: &C,
    files: serde_json::Value,
) -> serde_json::Value {
    execute_lua_envelope(
        client,
        include_str!("lua/review.lua"),
        serde_json::json!({ "op": "__define" }),
    )
    .await;
    execute_lua_envelope(
        client,
        include_str!("lua/surface.lua"),
        serde_json::json!({ "op": "sync", "marks": true, "files": files }),
    )
    .await
}

#[tokio::test]
#[traced_test]
#[cfg(any(unix, windows))]
async fn test_events_lua_subscribe_notify_read_and_cleanup() {
    use tokio::time::{Duration, timeout};

    let base = tempfile::tempdir().unwrap();
    let path = base.path().join("events.txt");
    std::fs::write(&path, "one\ntwo\n").unwrap();
    let ipc_path = generate_random_ipc_path();
    let (client, _guard) = setup_auto_connected_client_ipc(&ipc_path).await;
    open_scratch_file(&client, &path).await;

    let mut receiver = client.subscribe_events().expect("event receiver");
    let client_channel = client.channel_id().expect("channel id");
    let setup = execute_lua_envelope(
        &client,
        include_str!("lua/events.lua"),
        serde_json::json!({
            "op": "subscribe",
            "kind": "session",
            "channel": client_channel
        }),
    )
    .await;
    assert_eq!(setup["ok"], true, "{setup}");
    let channel = setup["result"]["channel"].as_u64().unwrap();
    assert!(channel > 0, "{setup}");
    assert!(setup["result"]["signature"].as_str().is_some());

    // Move the cursor to trigger a session event, routed separately from the
    // debug notification queue.
    client
        .execute_lua("vim.api.nvim_win_set_cursor(0, { 2, 1 })")
        .await
        .unwrap();
    let event = timeout(Duration::from_secs(2), receiver.recv())
        .await
        .expect("event arrives")
        .expect("event channel open");
    assert_eq!(event.name, "nvim_mcp_event");
    let payload = event.args.first().and_then(|arg| arg.as_str()).unwrap();
    let payload: serde_json::Value = serde_json::from_str(payload).unwrap();
    assert_eq!(payload["channel"], channel);
    assert_eq!(payload["kind"], "session");
    assert!(payload["signature"].as_str().is_some());

    // Debug notifications were not consumed by subscription routing.
    let debug_stats = client.execute_lua("return 1").await.unwrap();
    assert_eq!(debug_stats.as_i64(), Some(1));

    let session = execute_lua_envelope(
        &client,
        include_str!("lua/events.lua"),
        serde_json::json!({ "op": "read", "kind": "session" }),
    )
    .await;
    assert_eq!(session["ok"], true, "{session}");
    assert_eq!(session["result"]["window"]["cursor"]["line"], 1);
    assert_eq!(session["result"]["window"]["cursor"]["column"], 1);
    assert!(
        session["result"]["buffer"]["path"]
            .as_str()
            .unwrap()
            .ends_with("events.txt")
    );
    let selection = execute_lua_envelope(
        &client,
        include_str!("lua/events.lua"),
        serde_json::json!({ "op": "read", "kind": "selection" }),
    )
    .await;
    assert_eq!(selection["result"]["selection"]["active"], false);
    assert_eq!(selection["result"]["selection"]["range_known"], false);
    let buffers = execute_lua_envelope(
        &client,
        include_str!("lua/events.lua"),
        serde_json::json!({ "op": "read", "kind": "buffers" }),
    )
    .await;
    assert!(buffers["result"]["count"].as_u64().unwrap() >= 1);
    let quickfix = execute_lua_envelope(
        &client,
        include_str!("lua/events.lua"),
        serde_json::json!({ "op": "read", "kind": "quickfix" }),
    )
    .await;
    assert_eq!(quickfix["result"]["empty"], true);
    let diagnostics = execute_lua_envelope(
        &client,
        include_str!("lua/events.lua"),
        serde_json::json!({ "op": "read", "kind": "diagnostics" }),
    )
    .await;
    assert_eq!(diagnostics["result"]["total"], 0);

    // Poll reports the current signatures for subscribed kinds.
    client
        .execute_lua("vim.api.nvim_win_set_cursor(0, { 1, 0 })")
        .await
        .unwrap();
    let polled = execute_lua_envelope(
        &client,
        include_str!("lua/events.lua"),
        serde_json::json!({
            "op": "poll",
            "kinds": ["session", "quickfix"],
            "channel": client_channel
        }),
    )
    .await;
    assert_eq!(polled["ok"], true, "{polled}");
    assert!(polled["result"]["signatures"]["session"].as_str().is_some());
    assert!(
        polled["result"]["signatures"]["quickfix"]
            .as_str()
            .is_some()
    );

    // Unsubscribe cleans the final kind, augroup and timer on the target.
    let unsubscribe = execute_lua_envelope(
        &client,
        include_str!("lua/events.lua"),
        serde_json::json!({
            "op": "unsubscribe",
            "kind": "session",
            "channel": client_channel
        }),
    )
    .await;
    assert_eq!(unsubscribe["ok"], true, "{unsubscribe}");
    assert_eq!(unsubscribe["result"]["remaining_kinds"], 0);
    assert_eq!(unsubscribe["result"]["cleaned"], true);
    let cleaned = client
        .execute_lua(
            "local state = package.loaded['nvim_mcp.events_state']; return vim.json.encode({ channels = state and vim.tbl_count(state.channels) or 0 })",
        )
        .await
        .unwrap();
    let cleaned: serde_json::Value = serde_json::from_str(cleaned.as_str().unwrap()).unwrap();
    assert_eq!(cleaned["channels"], 0);
    // Repeated unsubscribe is idempotent.
    let repeat = execute_lua_envelope(
        &client,
        include_str!("lua/events.lua"),
        serde_json::json!({
            "op": "unsubscribe",
            "kind": "session",
            "channel": client_channel
        }),
    )
    .await;
    assert_eq!(repeat["ok"], true);
    assert_eq!(repeat["result"]["remaining_kinds"], 0);
}

#[tokio::test]
#[traced_test]
#[cfg(any(unix, windows))]
async fn test_review_marks_diff_attribution_shift_budget_and_cleanup() {
    let base = tempfile::tempdir().unwrap();
    let path = base.path().join("marks.txt");
    std::fs::write(&path, "alpha\nbeta\ngamma\n").unwrap();
    let ipc_path = generate_random_ipc_path();
    let (client, _guard) = setup_auto_connected_client_ipc(&ipc_path).await;
    open_scratch_file(&client, &path).await;
    let path_json = serde_json::to_string(&path.to_string_lossy()).unwrap();

    // Changed + added lines, verified agent attribution.
    std::fs::write(&path, "alpha\nBETA\ngamma\ndelta\n").unwrap();
    let synced = sync_with_marks(
        &client,
        serde_json::json!([{
            "path": path.to_string_lossy(),
            "verification": { "kind": "edit", "old": "beta", "new": "BETA" }
        }]),
    )
    .await;
    assert_eq!(synced["ok"], true, "{synced}");
    let result = &synced["result"]["results"][0];
    assert_eq!(result["status"], "refreshed");
    assert_eq!(result["attribution"], "agent");
    assert_eq!(result["mark_attribution"], "agent");
    assert_eq!(result["marks_created"], 2, "{synced}");
    assert_eq!(result["mark_counts"]["changed"], 1);
    assert_eq!(result["mark_counts"]["added"], 1);
    let batch_id = result["mark_batch_id"].as_u64().unwrap();

    let listed = execute_lua_envelope(
        &client,
        include_str!("lua/review.lua"),
        serde_json::json!({ "op": "list" }),
    )
    .await;
    let marks = listed["result"]["marks"].as_array().unwrap();
    assert_eq!(marks.len(), 2, "{listed}");
    let kinds: Vec<&str> = marks
        .iter()
        .map(|mark| mark["kind"].as_str().unwrap())
        .collect();
    assert!(
        kinds.contains(&"changed") && kinds.contains(&"added"),
        "{kinds:?}"
    );
    assert!(marks.iter().all(|mark| mark["batch_id"] == batch_id));
    assert!(marks.iter().all(|mark| mark["attribution"] == "agent"));

    // Duplicate sync is unchanged and creates no extra marks.
    let duplicate = sync_with_marks(
        &client,
        serde_json::json!([{
            "path": path.to_string_lossy(),
            "verification": { "kind": "edit", "old": "beta", "new": "BETA" }
        }]),
    )
    .await;
    assert_eq!(duplicate["result"]["results"][0]["status"], "unchanged");
    let after_duplicate = execute_lua_envelope(
        &client,
        include_str!("lua/review.lua"),
        serde_json::json!({ "op": "list" }),
    )
    .await;
    assert_eq!(after_duplicate["result"]["total"], 2);

    // A later edit above the marks shifts their positions while keeping them locatable.
    client
        .execute_lua("vim.api.nvim_buf_set_lines(0, 0, 0, false, { 'top' })")
        .await
        .unwrap();
    let shifted = execute_lua_envelope(
        &client,
        include_str!("lua/review.lua"),
        serde_json::json!({ "op": "list" }),
    )
    .await;
    let shifted_marks = shifted["result"]["marks"].as_array().unwrap();
    let changed = shifted_marks
        .iter()
        .find(|mark| mark["kind"] == "changed")
        .unwrap();
    let added = shifted_marks
        .iter()
        .find(|mark| mark["kind"] == "added")
        .unwrap();
    assert_eq!(changed["line"], 2);
    assert_eq!(added["line"], 4);

    // Path-only changes are attributed to an external change, not the agent.
    let unverified = base.path().join("unverified.txt");
    std::fs::write(&unverified, "old\n").unwrap();
    let unverified_json = serde_json::to_string(&unverified.to_string_lossy()).unwrap();
    client
        .execute_lua(&format!("vim.fn.bufload(vim.fn.bufadd({unverified_json}))"))
        .await
        .unwrap();
    std::fs::write(&unverified, "concurrent\n").unwrap();
    let external = sync_with_marks(
        &client,
        serde_json::json!([{
            "path": unverified.to_string_lossy(),
            "verification": { "kind": "edit", "old": "old", "new": "agent-value" }
        }]),
    )
    .await;
    assert_eq!(external["result"]["results"][0]["status"], "refreshed");
    assert_eq!(external["result"]["results"][0]["attribution"], "external");
    assert_eq!(
        external["result"]["results"][0]["mark_attribution"],
        "external"
    );

    // Deletion to an empty file anchors a valid deletion mark at line 0.
    let emptied = base.path().join("emptied.txt");
    std::fs::write(&emptied, "one\ntwo\n").unwrap();
    open_scratch_file(&client, &emptied).await;
    std::fs::write(&emptied, "").unwrap();
    let deleted = sync_with_marks(
        &client,
        serde_json::json!([{ "path": emptied.to_string_lossy() }]),
    )
    .await;
    assert_eq!(deleted["result"]["results"][0]["status"], "refreshed");
    assert_eq!(deleted["result"]["results"][0]["mark_counts"]["deleted"], 1);
    assert_eq!(deleted["result"]["results"][0]["attribution"], "external");

    // Review marks from explicit publish remain on save success while
    // modification marks are cleared; save failure keeps modification marks.
    let path_buf = client
        .execute_lua(&format!("return vim.fn.bufnr({path_json})"))
        .await
        .unwrap()
        .as_i64()
        .unwrap() as u64;
    client
        .execute_lua(&format!("vim.api.nvim_set_current_buf({path_buf})"))
        .await
        .unwrap();
    let published = execute_lua_envelope(
        &client,
        include_str!("lua/review.lua"),
        serde_json::json!({
            "op": "publish",
            "source": "findings",
            "findings": [{
                "path": path.to_string_lossy(),
                "line": 0,
                "character": 0,
                "message": "review finding",
                "severity": "error"
            }]
        }),
    )
    .await;
    assert_eq!(published["ok"], true, "{published}");
    let review_batch = published["result"]["batch_id"].as_u64().unwrap();
    assert_eq!(published["result"]["created"], 1);
    let failed_save = client
        .execute_lua(
            "local ok = pcall(function() vim.cmd('write /nonexistent-dir-for-review/out.txt') end); return vim.json.encode({ ok = ok })",
        )
        .await
        .unwrap();
    let failed_save: serde_json::Value =
        serde_json::from_str(failed_save.as_str().unwrap()).unwrap();
    assert_eq!(failed_save["ok"], false);
    let before_save = execute_lua_envelope(
        &client,
        include_str!("lua/review.lua"),
        serde_json::json!({ "op": "list", "buffer": path_buf }),
    )
    .await;
    assert!(
        before_save["result"]["marks"]
            .as_array()
            .unwrap()
            .iter()
            .any(|mark| mark["kind"] == "changed"),
        "failed save must keep modification marks"
    );
    client.execute_lua("vim.cmd.write()").await.unwrap();
    let after_save = execute_lua_envelope(
        &client,
        include_str!("lua/review.lua"),
        serde_json::json!({ "op": "list", "buffer": path_buf }),
    )
    .await;
    let remaining = after_save["result"]["marks"].as_array().unwrap();
    assert!(
        remaining.iter().all(|mark| mark["kind"] == "review"),
        "save success must clear modification marks only: {remaining:?}"
    );
    assert!(
        remaining
            .iter()
            .any(|mark| mark["batch_id"] == review_batch && mark["message"] == "review finding")
    );
    let cleared = execute_lua_envelope(
        &client,
        include_str!("lua/review.lua"),
        serde_json::json!({ "op": "clear", "batch_id": review_batch }),
    )
    .await;
    assert_eq!(cleared["result"]["cleared_marks"], 1);
    let after_clear = execute_lua_envelope(
        &client,
        include_str!("lua/review.lua"),
        serde_json::json!({ "op": "list", "buffer": path_buf }),
    )
    .await;
    assert_eq!(after_clear["result"]["total"], 0);

    // A large diff over the budget refreshes the buffer but skips marks.
    let big = base.path().join("big.txt");
    let old_lines: Vec<String> = (0..600).map(|index| format!("old-{index}")).collect();
    std::fs::write(&big, old_lines.join("\n") + "\n").unwrap();
    open_scratch_file(&client, &big).await;
    let new_lines: Vec<String> = (0..600).map(|index| format!("new-{index}")).collect();
    std::fs::write(&big, new_lines.join("\n") + "\n").unwrap();
    let budget = sync_with_marks(
        &client,
        serde_json::json!([{ "path": big.to_string_lossy() }]),
    )
    .await;
    assert_eq!(budget["result"]["results"][0]["status"], "refreshed");
    assert_eq!(
        budget["result"]["results"][0]["marks_skipped_reason"],
        "diff_budget_exceeded"
    );
    let _ = batch_id;
}

#[tokio::test]
#[traced_test]
#[cfg(any(unix, windows))]
async fn test_surface_sync_refreshes_clean_and_preserves_conflicts() {
    let base = tempfile::tempdir().unwrap();
    let clean = base.path().join("clean.txt");
    let dirty = base.path().join("dirty.txt");
    let unopened = base.path().join("unopened.txt");
    std::fs::write(&clean, "clean-old\n").unwrap();
    std::fs::write(&dirty, "dirty-old\n").unwrap();
    std::fs::write(&unopened, "unopened\n").unwrap();
    let ipc_path = generate_random_ipc_path();
    let (client, _guard) = setup_auto_connected_client_ipc(&ipc_path).await;
    open_scratch_file(&client, &clean).await;
    let clean_quoted = serde_json::to_string(&clean.to_string_lossy()).unwrap();
    let dirty_quoted = serde_json::to_string(&dirty.to_string_lossy()).unwrap();
    client
        .execute_lua(&format!(
            "vim.fn.bufload(vim.fn.bufadd({dirty_quoted})); vim.api.nvim_buf_set_lines(vim.fn.bufnr({dirty_quoted}), 0, 0, false, {{ 'UNSAVED' }}); vim.o.tabstop = 9"
        ))
        .await
        .unwrap();
    let before = visible_state(&client).await;
    // External client changes both files on disk.
    std::fs::write(&clean, "clean-new\n").unwrap();
    std::fs::write(&dirty, "dirty-new\n").unwrap();

    let params = serde_json::json!({
        "op": "sync",
        "files": [
            clean.to_string_lossy(),
            dirty.to_string_lossy(),
            unopened.to_string_lossy()
        ]
    });
    let raw = client
        .execute_lua_with_args(
            include_str!("lua/surface.lua"),
            vec![rmpv::Value::from(params.to_string())],
        )
        .await
        .unwrap();
    let envelope: serde_json::Value = serde_json::from_str(raw.as_str().unwrap()).unwrap();
    assert_eq!(envelope["ok"], true, "{envelope}");
    let results = envelope["result"]["results"].as_array().unwrap();
    assert_eq!(results.len(), 3);
    assert_eq!(results[0]["status"], "refreshed");
    assert_eq!(results[0]["attribution"], "external");
    assert_eq!(results[0]["modified"], false);
    assert_eq!(results[1]["status"], "conflict");
    assert_eq!(results[1]["modified"], true);
    assert_eq!(results[1]["disk_differs"], true);
    assert_eq!(results[2]["status"], "not_loaded");

    let clean_lines = client
        .execute_lua(&format!(
            "return table.concat(vim.api.nvim_buf_get_lines(vim.fn.bufnr({clean_quoted}), 0, -1, false), '\\n')"
        ))
        .await
        .unwrap()
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(clean_lines, "clean-new");
    let dirty_lines = client
        .execute_lua(&format!(
            "return table.concat(vim.api.nvim_buf_get_lines(vim.fn.bufnr({dirty_quoted}), 0, -1, false), '\\n')"
        ))
        .await
        .unwrap()
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(dirty_lines, "UNSAVED\ndirty-old");
    let dirty_modified = client
        .execute_lua(&format!(
            "return vim.bo[vim.fn.bufnr({dirty_quoted})].modified"
        ))
        .await
        .unwrap()
        .as_bool()
        .unwrap();
    assert!(dirty_modified, "conflict must keep the modified flag");
    let tabstop = client
        .execute_lua("return vim.o.tabstop")
        .await
        .unwrap()
        .as_i64()
        .unwrap();
    assert_eq!(tabstop, 9);
    let after = visible_state(&client).await;
    assert_eq!(after["win"], before["win"]);
    assert_eq!(after["buf"], before["buf"]);
    assert_eq!(after["cursor"], before["cursor"]);
    let unopened_quoted = serde_json::to_string(&unopened.to_string_lossy()).unwrap();
    let unopened_exists = client
        .execute_lua(&format!("return vim.fn.bufexists({unopened_quoted})"))
        .await
        .unwrap()
        .as_i64()
        .unwrap();
    assert_eq!(unopened_exists, 0, "unopened files must not be loaded");
}

#[tokio::test]
#[traced_test]
#[cfg(any(unix, windows))]
async fn test_quickfix_publish_keeps_source_and_focus_unchanged() {
    let base = tempfile::tempdir().unwrap();
    let path = base.path().join("review.txt");
    let original = "first\nsecond\nthird\n";
    std::fs::write(&path, original).unwrap();
    let ipc_path = generate_random_ipc_path();
    let (client, _guard) = setup_auto_connected_client_ipc(&ipc_path).await;
    open_scratch_file(&client, &path).await;
    client
        .execute_lua("vim.api.nvim_win_set_cursor(0, { 2, 0 })")
        .await
        .unwrap();
    let before = visible_state(&client).await;

    let params = serde_json::json!({
        "op": "publish",
        "title": "review",
        "source": "nvim-mcp-test",
        "findings": [{
            "document": {
                "path": path.to_string_lossy(),
                "line": 2,
                "character": 1
            },
            "message": "finding"
        }]
    });
    let raw = client
        .execute_lua_with_args(
            include_str!("lua/quickfix.lua"),
            vec![rmpv::Value::from(params.to_string())],
        )
        .await
        .unwrap();
    let published: serde_json::Value = serde_json::from_str(raw.as_str().unwrap()).unwrap();
    assert_eq!(published["ok"], true, "{published}");
    assert_eq!(published["result"]["size"], 1);
    assert_eq!(published["result"]["opened_window"], false);

    let get_params = serde_json::json!({ "op": "get" });
    let raw = client
        .execute_lua_with_args(
            include_str!("lua/quickfix.lua"),
            vec![rmpv::Value::from(get_params.to_string())],
        )
        .await
        .unwrap();
    let listed: serde_json::Value = serde_json::from_str(raw.as_str().unwrap()).unwrap();
    assert_eq!(listed["ok"], true, "{listed}");
    assert_eq!(listed["result"]["items"][0]["line"], 2);
    assert_eq!(listed["result"]["items"][0]["character"], 1);
    assert_eq!(listed["result"]["items"][0]["text"], "finding");
    assert_eq!(listed["result"]["context"], "nvim-mcp-test");

    // Publishing must not modify the source file, buffer text or focus.
    assert_eq!(std::fs::read_to_string(&path).unwrap(), original);
    let unchanged = visible_state(&client).await;
    assert_eq!(unchanged["win"], before["win"]);
    assert_eq!(unchanged["buf"], before["buf"]);
    assert_eq!(unchanged["cursor"], before["cursor"]);
    let lines = client
        .execute_lua("return table.concat(vim.api.nvim_buf_get_lines(0, 0, -1, false), '\\n')")
        .await
        .unwrap()
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(lines, "first\nsecond\nthird");
}

#[tokio::test]
#[traced_test]
#[cfg(any(unix, windows))]
async fn test_read_document_checked_refuses_changed_context() {
    use crate::neovim::{DocumentExpectation, DocumentIdentifier};

    let base = tempfile::tempdir().unwrap();
    let path = base.path().join("read.txt");
    std::fs::write(&path, "alpha\nbeta\n").unwrap();

    let ipc_path = generate_random_ipc_path();
    let (client, _guard) = setup_auto_connected_client_ipc(&ipc_path).await;
    open_scratch_file(&client, &path).await;

    let buffer = current_buffer(&client).await;
    let tick = current_tick(&client).await;
    let expected = DocumentExpectation {
        buffer_id: Some(buffer),
        path: Some(path.to_string_lossy().into_owned()),
        changedtick: Some(tick),
    };

    let content = client
        .read_document_checked(
            DocumentIdentifier::BufferId(buffer),
            0,
            -1,
            Some(expected.clone()),
        )
        .await
        .expect("unchanged context reads");
    assert_eq!(content, "alpha\nbeta");

    // Reading absolute-path documents resolves the same loaded buffer.
    let by_path = client
        .read_document_checked(
            DocumentIdentifier::AbsolutePath(path.clone()),
            0,
            -1,
            Some(expected.clone()),
        )
        .await
        .expect("path document resolves to the verified buffer");
    assert_eq!(by_path, "alpha\nbeta");

    // A different buffer id than the document is a drift, not a redirect.
    client.execute_lua("vim.cmd.enew()").await.unwrap();
    let other = current_buffer(&client).await;
    let error = client
        .read_document_checked(
            DocumentIdentifier::BufferId(buffer),
            0,
            -1,
            Some(DocumentExpectation {
                buffer_id: Some(other),
                path: None,
                changedtick: None,
            }),
        )
        .await
        .expect_err("document and expectation must name the same buffer");
    assert!(
        matches!(&error, crate::neovim::NeovimError::Api(message) if message.starts_with("context_changed:")),
        "{error:?}"
    );

    // An edit invalidates the observed tick.
    client
        .execute_lua(&format!(
            "vim.api.nvim_buf_set_lines({buffer}, 0, -1, false, {{ 'edited' }})"
        ))
        .await
        .unwrap();
    let error = client
        .read_document_checked(
            DocumentIdentifier::BufferId(buffer),
            0,
            -1,
            Some(DocumentExpectation {
                buffer_id: Some(buffer),
                path: None,
                changedtick: Some(tick),
            }),
        )
        .await
        .expect_err("changedtick drift is refused");
    assert!(
        matches!(&error, crate::neovim::NeovimError::Api(message) if message.starts_with("context_changed:")),
        "{error:?}"
    );
}

#[tokio::test]
#[traced_test]
#[cfg(any(unix, windows))]
async fn test_read_document_unifies_line_ranges_across_identifiers() {
    use crate::neovim::DocumentIdentifier;

    let project_root = std::path::PathBuf::from(current_project_root());
    let base = tempfile::Builder::new()
        .prefix("nvim-mcp-read-range-")
        .tempdir_in(&project_root)
        .expect("project-root temp dir");
    let path = base.path().join("range.txt");
    std::fs::write(&path, "A\nB\nC\n").unwrap();
    let relative = path.strip_prefix(&project_root).unwrap().to_path_buf();

    let ipc_path = generate_random_ipc_path();
    let (client, _guard) = setup_auto_connected_client_ipc(&ipc_path).await;
    open_scratch_file(&client, &path).await;
    let buffer = current_buffer(&client).await;

    let identifiers = [
        DocumentIdentifier::BufferId(buffer),
        DocumentIdentifier::ProjectRelativePath(relative.clone()),
        DocumentIdentifier::AbsolutePath(path.clone()),
    ];
    let ranges = [
        (0, 1, "A"),
        (1, 2, "B"),
        (2, -1, "C"),
        (1, 1, ""),
        (3, 3, ""),
        (0, -1, "A\nB\nC"),
    ];
    for identifier in &identifiers {
        for (start, end, expected) in ranges {
            let content = client
                .read_document_checked(identifier.clone(), start, end, None)
                .await
                .unwrap_or_else(|error| {
                    panic!("{identifier:?} read [{start}, {end}) failed: {error}")
                });
            assert_eq!(
                content, expected,
                "{identifier:?} read [{start}, {end}) returned wrong content"
            );
        }
    }

    // Buffer 0 keeps reading the current buffer.
    let current = client
        .read_document_checked(DocumentIdentifier::BufferId(0), 1, 2, None)
        .await
        .expect("buffer 0 reads the current buffer");
    assert_eq!(current, "B");

    // Invalid ranges are parameter errors that name the range and line count.
    for (start, end, range_text, reason) in [
        (-1, 1, "[-1, 1)", "start must be >= 0"),
        (0, -2, "[0, -2)", "end must be >= -1"),
        (2, 1, "[2, 1)", "start must not exceed end"),
        (0, 4, "[0, 4)", "exceeds"),
        (4, -1, "[4, -1)", "exceeds"),
        (4, 4, "[4, 4)", "exceeds"),
    ] {
        for identifier in &identifiers {
            let error = client
                .read_document_checked(identifier.clone(), start, end, None)
                .await
                .expect_err("invalid range must be refused");
            let message = error.to_string();
            assert!(message.contains(range_text), "{identifier:?}: {message}");
            assert!(message.contains("3 line(s)"), "{identifier:?}: {message}");
            assert!(message.contains(reason), "{identifier:?}: {message}");
        }
    }

    // Invalid and unloaded buffers have explicit reasons.
    let invalid = client
        .read_document_checked(DocumentIdentifier::BufferId(999_999), 0, 1, None)
        .await
        .expect_err("invalid buffer must be refused");
    assert!(
        invalid.to_string().contains("invalid buffer id: 999999"),
        "{invalid}"
    );
    let unloaded_path = format!("/tmp/unloaded-{}.txt", generate_random_id());
    let unloaded = client
        .execute_lua(&format!(
            "return vim.fn.bufadd({})",
            serde_json::to_string(&unloaded_path).unwrap()
        ))
        .await
        .unwrap()
        .as_i64()
        .unwrap() as u64;
    let error = client
        .read_document_checked(DocumentIdentifier::BufferId(unloaded), 0, 1, None)
        .await
        .expect_err("unloaded buffer must be refused");
    assert!(error.to_string().contains("is not loaded"), "{error}");
}

#[tokio::test]
#[traced_test]
#[cfg(any(unix, windows))]
async fn test_read_document_empty_chinese_and_unsaved_buffers() {
    use crate::neovim::DocumentIdentifier;

    let project_root = std::path::PathBuf::from(current_project_root());
    let base = tempfile::Builder::new()
        .prefix("nvim-mcp-read-special-")
        .tempdir_in(&project_root)
        .expect("project-root temp dir");

    let ipc_path = generate_random_ipc_path();
    let (client, _guard) = setup_auto_connected_client_ipc(&ipc_path).await;

    // Empty file: one logical empty line, valid empty ranges return "".
    let empty = base.path().join("empty.txt");
    std::fs::write(&empty, "").unwrap();
    let empty_rel = empty.strip_prefix(&project_root).unwrap().to_path_buf();
    open_scratch_file(&client, &empty).await;
    let empty_buffer = current_buffer(&client).await;
    let empty_ids = [
        DocumentIdentifier::BufferId(empty_buffer),
        DocumentIdentifier::ProjectRelativePath(empty_rel),
        DocumentIdentifier::AbsolutePath(empty.clone()),
    ];
    for identifier in &empty_ids {
        for (start, end) in [(0, -1), (0, 1), (0, 0), (1, 1)] {
            let content = client
                .read_document_checked(identifier.clone(), start, end, None)
                .await
                .unwrap_or_else(|error| panic!("{identifier:?} [{start}, {end}): {error}"));
            assert_eq!(content, "", "{identifier:?} [{start}, {end})");
        }
        let error = client
            .read_document_checked(identifier.clone(), 0, 2, None)
            .await
            .expect_err("out of range on empty file");
        assert!(error.to_string().contains("1 line(s)"), "{error}");
    }

    // Chinese text slicing by line, not byte.
    let chinese = base.path().join("chinese.txt");
    std::fs::write(&chinese, "中文\n第二行\n").unwrap();
    let chinese_rel = chinese.strip_prefix(&project_root).unwrap().to_path_buf();
    open_scratch_file(&client, &chinese).await;
    let chinese_buffer = current_buffer(&client).await;
    let chinese_ids = [
        DocumentIdentifier::BufferId(chinese_buffer),
        DocumentIdentifier::ProjectRelativePath(chinese_rel),
        DocumentIdentifier::AbsolutePath(chinese.clone()),
    ];
    for identifier in &chinese_ids {
        for (start, end, expected) in [(0, 1, "中文"), (1, 2, "第二行"), (0, -1, "中文\n第二行")]
        {
            let content = client
                .read_document_checked(identifier.clone(), start, end, None)
                .await
                .unwrap();
            assert_eq!(content, expected, "{identifier:?} [{start}, {end})");
        }
    }

    // Unsaved modifications are visible through the buffer only.
    let saved = base.path().join("saved.txt");
    std::fs::write(&saved, "A\nB\nC\n").unwrap();
    let saved_rel = saved.strip_prefix(&project_root).unwrap().to_path_buf();
    open_scratch_file(&client, &saved).await;
    let saved_buffer = current_buffer(&client).await;
    client
        .execute_lua(&format!(
            "vim.api.nvim_buf_set_lines({saved_buffer}, 1, 2, false, {{ 'B-edited' }})"
        ))
        .await
        .unwrap();
    let edited = client
        .read_document_checked(DocumentIdentifier::BufferId(saved_buffer), 0, -1, None)
        .await
        .unwrap();
    assert_eq!(edited, "A\nB-edited\nC");
    let edited_current = client
        .read_document_checked(DocumentIdentifier::BufferId(0), 0, -1, None)
        .await
        .unwrap();
    assert_eq!(edited_current, "A\nB-edited\nC");
    for identifier in [
        DocumentIdentifier::ProjectRelativePath(saved_rel),
        DocumentIdentifier::AbsolutePath(saved.clone()),
    ] {
        let on_disk = client
            .read_document_checked(identifier.clone(), 0, -1, None)
            .await
            .unwrap();
        assert_eq!(
            on_disk, "A\nB\nC",
            "{identifier:?} must read the saved file, not unsaved changes"
        );
    }
}

// =============================================================================
// Fast editor mode probe (U2)
// =============================================================================

#[tokio::test]
#[traced_test]
#[cfg(any(unix, windows))]
async fn test_fast_mode_probe_answers_while_lua_call_is_pending() {
    use std::time::Duration;

    let ipc_path = generate_random_ipc_path();
    let (client, _guard) = setup_auto_connected_client_ipc(&ipc_path).await;

    let pending_client = client.clone();
    let pending = tokio::spawn(async move {
        pending_client
            .execute_lua_bounded(
                "vim.wait(400, function() return false end); return 'slow'",
                Vec::new(),
                Duration::from_secs(5),
            )
            .await
    });
    tokio::time::sleep(Duration::from_millis(80)).await;
    let mode = tokio::time::timeout(
        Duration::from_secs(1),
        client.get_editor_mode(Duration::from_millis(200)),
    )
    .await
    .expect("fast probe must be bounded")
    .expect("fast probe must answer while the Lua call is pending");
    assert_eq!(mode.mode, "n", "{mode:?}");
    assert!(!mode.blocking, "{mode:?}");

    let slow = pending.await.expect("pending task");
    assert_eq!(slow.expect("pending call").as_str(), Some("slow"));
}

#[tokio::test]
#[traced_test]
#[cfg(any(unix, windows))]
async fn test_fast_mode_probe_timeout_does_not_break_later_probe_or_hide_disconnect() {
    use std::time::Duration;

    let ipc_path = generate_random_ipc_path();
    let child = setup_neovim_instance_ipc(&ipc_path).await;
    let mut guard = NeovimIpcGuard::new(child, ipc_path.clone());
    let mut client = NeovimClient::default();
    client
        .connect_path(&ipc_path)
        .await
        .expect("connect to instance");

    // A synchronous busy loop blocks the Neovim event loop, so the mode probe
    // cannot answer within the budget.
    let busy_client = client.clone();
    let busy = tokio::spawn(async move {
        busy_client
            .execute_lua_bounded(
                "local t = vim.uv.hrtime(); while vim.uv.hrtime() - t < 450e6 do end; return 'done'",
                Vec::new(),
                Duration::from_secs(5),
            )
            .await
    });
    tokio::time::sleep(Duration::from_millis(50)).await;
    for attempt in 0..2 {
        let error = client
            .get_editor_mode(Duration::from_millis(50))
            .await
            .expect_err("probe must time out while the loop is blocked");
        assert_eq!(error.kind(), "timeout", "attempt {attempt}: {error}");
    }
    let busy_result = busy.await.expect("busy task");
    assert_eq!(busy_result.expect("busy call").as_str(), Some("done"));

    // Once the late reply arrives, the next probe is a fresh fast request.
    let recovered = tokio::time::timeout(
        Duration::from_secs(1),
        client.get_editor_mode(Duration::from_millis(200)),
    )
    .await
    .expect("recovered probe bounded")
    .expect("probe answers after the late reply");
    assert_eq!(recovered.mode, "n");

    // Disconnect while a probe is pending reports connection loss, not a new
    // incorrect mode sample.
    let busy_client = client.clone();
    let busy = tokio::spawn(async move {
        busy_client
            .execute_lua_bounded(
                "local t = vim.uv.hrtime(); while vim.uv.hrtime() - t < 400e6 do end; return 'done'",
                Vec::new(),
                Duration::from_secs(5),
            )
            .await
    });
    tokio::time::sleep(Duration::from_millis(50)).await;
    let _timed_out = client
        .get_editor_mode(Duration::from_millis(40))
        .await
        .expect_err("probe must time out before the peer closes");
    guard.kill().expect("close peer");
    let error = tokio::time::timeout(
        Duration::from_secs(2),
        client.get_editor_mode(Duration::from_millis(500)),
    )
    .await
    .expect("disconnect must resolve the pending probe")
    .expect_err("closed peer must not produce a mode sample");
    assert_eq!(error.kind(), "connection_lost", "{error}");
    let _ = busy.await;
}
