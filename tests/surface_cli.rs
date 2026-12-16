#![cfg(unix)]

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

const BIN: &str = env!("CARGO_BIN_EXE_nvim-mcp");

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
        std::fs::create_dir_all(&runtime).unwrap();
        std::fs::create_dir_all(&plugin).unwrap();
        Self {
            temp,
            runtime,
            plugin,
        }
    }

    fn project(&self, name: &str) -> PathBuf {
        let dir = self.temp.path().join(name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::canonicalize(dir).unwrap()
    }

    fn command(&self, cwd: &Path) -> Command {
        let mut command = Command::new(BIN);
        command
            .current_dir(cwd)
            .env("NVIM_MCP_RUNTIME_DIR", &self.runtime)
            .env("NVIM_MCP_PLUGIN_DIR", &self.plugin)
            .env_remove("NVIM");
        command
    }

    fn run(&self, cwd: &Path, args: &[&str], stdin: Option<&str>) -> Output {
        let mut command = self.command(cwd);
        command.args(args);
        if stdin.is_some() {
            command.stdin(Stdio::piped());
        } else {
            command.stdin(Stdio::null());
        }
        command.stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut child = command.spawn().expect("spawn");
        if let Some(input) = stdin {
            child
                .stdin
                .take()
                .unwrap()
                .write_all(input.as_bytes())
                .unwrap();
        }
        child.wait_with_output().expect("wait")
    }

    fn hook(&self, project: &Path, extra: &[&str], event: &Value) -> (Output, Value) {
        let mut args = vec!["hook".to_string(), "--project".to_string()];
        args.push(project.to_string_lossy().into_owned());
        args.extend(extra.iter().map(|value| value.to_string()));
        let borrowed: Vec<&str> = args.iter().map(String::as_str).collect();
        let output = self.run(project, &borrowed, Some(&event.to_string()));
        let parsed: Value = serde_json::from_slice(&output.stdout).unwrap_or_else(|error| {
            panic!(
                "hook stdout is not JSON: {error}\nstdout: {}\nstderr: {}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            )
        });
        (output, parsed)
    }

    fn start_nvim(&self, name: &str, cwd: &Path, files: &[&Path]) -> Nvim {
        let socket = self.runtime.join(name);
        let mut command = Command::new("nvim");
        command
            .args(["-n", "-i", "NONE", "-u", "NONE", "--headless", "--listen"])
            .arg(&socket)
            .current_dir(cwd)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        for file in files {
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
        // Give Neovim a moment to finish loading the initial files.
        std::thread::sleep(Duration::from_millis(150));
        Nvim { child, socket }
    }
}

struct Nvim {
    child: Child,
    socket: PathBuf,
}

impl Nvim {
    fn remote(&self, lua: &str) -> Value {
        let wrapped = format!("(function()\n{lua}\nend)()");
        let expr = format!("luaeval({})", json!(wrapped));
        let output = Command::new("nvim")
            .args([
                "--headless",
                "--server",
                self.socket.to_str().unwrap(),
                "--remote-expr",
                &expr,
            ])
            .output()
            .expect("remote-expr");
        assert!(
            output.status.success(),
            "remote-expr failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let text = String::from_utf8(output.stdout).unwrap();
        let trimmed = text.trim();
        if trimmed == "vim.NIL" || trimmed.is_empty() {
            return Value::Null;
        }
        serde_json::from_str(trimmed).unwrap_or_else(|error| {
            panic!(
                "remote result not JSON: {error}; stdout={text:?} stderr={}",
                String::from_utf8_lossy(&output.stderr)
            )
        })
    }

    fn buffer_lines(&self, path: &Path) -> Vec<String> {
        let path_json = serde_json::to_string(&path.to_string_lossy()).unwrap();
        let value = self.remote(&format!(
            "return vim.json.encode({{ lines = vim.api.nvim_buf_get_lines(vim.fn.bufnr({path_json}), 0, -1, false), modified = vim.bo[vim.fn.bufnr({path_json})].modified }})"
        ));
        value["lines"]
            .as_array()
            .unwrap()
            .iter()
            .map(|line| line.as_str().unwrap().to_string())
            .collect()
    }

    fn buffer_modified(&self, path: &Path) -> bool {
        let path_json = serde_json::to_string(&path.to_string_lossy()).unwrap();
        self.remote(&format!(
            "return vim.json.encode(vim.bo[vim.fn.bufnr({path_json})].modified)"
        ))
        .as_bool()
        .unwrap()
    }

    fn current_state(&self) -> Value {
        self.remote("return vim.json.encode({win = vim.api.nvim_get_current_win(), buf = vim.api.nvim_get_current_buf(), cursor = vim.api.nvim_win_get_cursor(0), wins = #vim.api.nvim_tabpage_list_wins(0), tabstop = vim.o.tabstop})")
    }

    fn extmark_count(&self, path: &Path) -> u64 {
        let path_json = serde_json::to_string(&path.to_string_lossy()).unwrap();
        self.remote(&format!(
            "local ns = vim.api.nvim_get_namespaces()['nvim-mcp-review']; if not ns then return vim.json.encode(0) end; local buf = vim.fn.bufnr({path_json}); if buf < 1 then return vim.json.encode(0) end; return vim.json.encode(#vim.api.nvim_buf_get_extmarks(buf, ns, 0, -1, {{}}))"
        ))
        .as_u64()
        .unwrap()
    }
}

impl Drop for Nvim {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn claude_event(tool: &str, path: &Path) -> Value {
    json!({
        "hook_event_name": "PostToolUse",
        "tool_name": tool,
        "tool_input": { "file_path": path.to_string_lossy() },
        "tool_response": { "success": true }
    })
}

fn codex_patch_event(patch: &str) -> Value {
    json!({
        "hook_event_name": "PostToolUse",
        "tool_name": "apply_patch",
        "tool_input": { "command": patch },
        "tool_response": { "success": true }
    })
}

fn result_for<'a>(report: &'a Value, path: &Path) -> &'a Value {
    let canonical = path.to_string_lossy();
    report["results"]
        .as_array()
        .unwrap()
        .iter()
        .find(|result| {
            result["path"]
                .as_str()
                .is_some_and(|value| value == canonical.as_ref())
        })
        .unwrap_or_else(|| panic!("no result for {}: {report}", canonical))
}

#[test]
fn claude_and_codex_events_sync_clean_buffers_and_skip_unsupported_inputs() {
    let sandbox = Sandbox::new();
    let project = sandbox.project("demo");
    let clean = project.join("clean.txt");
    let unopened = project.join("unopened.txt");
    let x = project.join("x.txt");
    let y = project.join("y.txt");
    let dirty = project.join("dirty.txt");
    let old_name = project.join("old.txt");
    let moved = project.join("moved.txt");
    let added = project.join("added.txt");
    let deleted = project.join("deleted.txt");
    for (path, text) in [
        (&clean, "clean-old\n"),
        (&unopened, "unopened\n"),
        (&x, "x-old\n"),
        (&y, "y-old\n"),
        (&dirty, "dirty-old\n"),
        (&old_name, "old\n"),
        (&deleted, "deleted\n"),
    ] {
        std::fs::write(path, text).unwrap();
    }
    let nvim = sandbox.start_nvim("claude.sock", &project, &[&clean]);
    nvim.remote(&format!(
        "vim.o.tabstop = 7; vim.api.nvim_win_set_cursor(0, {{1, 1}}); for _, p in ipairs({{{}, {}, {}, {}}}) do vim.fn.bufload(vim.fn.bufadd(p)) end; vim.api.nvim_buf_set_lines(vim.fn.bufnr({}), 0, 0, false, {{'UNSAVED'}})",
        serde_json::to_string(&x.to_string_lossy()).unwrap(),
        serde_json::to_string(&y.to_string_lossy()).unwrap(),
        serde_json::to_string(&dirty.to_string_lossy()).unwrap(),
        serde_json::to_string(&old_name.to_string_lossy()).unwrap(),
        serde_json::to_string(&dirty.to_string_lossy()).unwrap()
    ));
    let before = nvim.current_state();

    // Claude Edit refreshes a clean loaded buffer.
    std::fs::write(&clean, "clean-new\n").unwrap();
    let (_, claude) = sandbox.hook(&project, &[], &claude_event("Edit", &clean));
    assert_eq!(claude["status"], "completed", "{claude}");
    assert_eq!(claude["client"], "claude");
    assert_eq!(claude["event"], "PostToolUse");
    assert_eq!(claude["tool"], "Edit");
    assert_eq!(result_for(&claude, &clean)["status"], "refreshed");
    assert_eq!(result_for(&claude, &clean)["attribution"], "external");
    assert_eq!(nvim.buffer_lines(&clean), vec!["clean-new"]);
    assert!(!nvim.buffer_modified(&clean));
    let after = nvim.current_state();
    assert_eq!(after["win"], before["win"]);
    assert_eq!(after["buf"], before["buf"]);
    assert_eq!(after["cursor"], before["cursor"]);
    assert_eq!(after["tabstop"], 7);

    // Claude Write for an unopened file reports not_loaded and never loads it.
    let (_, write) = sandbox.hook(&project, &[], &claude_event("Write", &unopened));
    assert_eq!(write["status"], "completed", "{write}");
    assert_eq!(result_for(&write, &unopened)["status"], "not_loaded");
    let unopened_exists = nvim.remote(&format!(
        "return vim.json.encode(vim.fn.bufexists({}))",
        serde_json::to_string(&unopened.to_string_lossy()).unwrap()
    ));
    assert_eq!(
        unopened_exists.as_u64(),
        Some(0),
        "unopened file must not be loaded"
    );

    // Codex multi-file patch: updates, moved destination, add, conflict, delete and duplicate.
    std::fs::write(&x, "x-new\n").unwrap();
    std::fs::write(&y, "y-new\n").unwrap();
    std::fs::write(&dirty, "dirty-external\n").unwrap();
    std::fs::write(&moved, "moved\n").unwrap();
    std::fs::write(&added, "added\n").unwrap();
    std::fs::remove_file(&old_name).unwrap();
    std::fs::remove_file(&deleted).unwrap();
    let patch = format!(
        "*** Begin Patch\n*** Update File: x.txt\n@@\n-x-old\n+x-new\n*** Update File: y.txt\n@@\n-y-old\n+y-new\n*** Update File: x.txt\n@@\n*** Update File: old.txt\n*** Move to: moved.txt\n@@\n-old\n+moved\n*** Add File: added.txt\n+added\n*** Update File: dirty.txt\n@@\n-dirty-old\n+dirty-external\n*** Delete File: deleted.txt\n*** End Patch\n"
    );
    let (_, codex) = sandbox.hook(&project, &[], &codex_patch_event(&patch));
    assert_eq!(codex["status"], "completed", "{codex}");
    assert_eq!(codex["client"], "codex");
    assert_eq!(codex["tool"], "apply_patch");
    assert_eq!(result_for(&codex, &x)["status"], "refreshed");
    assert_eq!(result_for(&codex, &y)["status"], "refreshed");
    let moved_result = result_for(&codex, &moved);
    assert_eq!(moved_result["status"], "not_loaded");
    assert_eq!(moved_result["operation"], "move");
    assert!(
        moved_result["previous_path"]
            .as_str()
            .unwrap()
            .ends_with("old.txt")
    );
    assert_eq!(result_for(&codex, &added)["status"], "not_loaded");
    assert_eq!(result_for(&codex, &dirty)["status"], "conflict");
    assert_eq!(result_for(&codex, &dirty)["modified"], true);
    assert_eq!(result_for(&codex, &deleted)["status"], "skipped");
    assert_eq!(
        result_for(&codex, &deleted)["reason"],
        "delete_not_supported"
    );
    assert_eq!(
        codex["results"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|result| result["path"] == x.to_string_lossy().as_ref())
            .count(),
        1,
        "duplicate patch target must be deduplicated"
    );
    assert_eq!(nvim.buffer_lines(&x), vec!["x-new"]);
    assert_eq!(nvim.buffer_lines(&y), vec!["y-new"]);
    assert_eq!(
        nvim.buffer_lines(&dirty),
        vec!["UNSAVED", "dirty-old"],
        "conflicting buffer must keep unsaved text"
    );
    assert!(nvim.buffer_modified(&dirty));

    // Unknown, failed and malformed inputs are skipped with reasons.
    let (_, pre) = sandbox.hook(
        &project,
        &[],
        &json!({"hook_event_name": "PreToolUse", "tool_name": "Edit", "tool_input": {"file_path": clean}}),
    );
    assert_eq!(pre["status"], "skipped");
    assert_eq!(pre["skipped"][0]["reason"], "unsupported_event");
    let (_, failed) = sandbox.hook(
        &project,
        &[],
        &json!({
            "hook_event_name": "PostToolUse",
            "tool_name": "Edit",
            "tool_input": { "file_path": clean },
            "tool_response": { "is_error": true }
        }),
    );
    assert_eq!(failed["status"], "skipped");
    assert_eq!(failed["skipped"][0]["reason"], "failed_operation");
    let (_, unknown_tool) = sandbox.hook(
        &project,
        &[],
        &json!({"hook_event_name": "PostToolUse", "tool_name": "Bash", "tool_input": {"command": "ls"}}),
    );
    assert_eq!(unknown_tool["status"], "skipped");
    assert_eq!(unknown_tool["skipped"][0]["reason"], "unsupported_tool");
    let (_, bad_json) = sandbox.hook(&project, &[], &json!({"not_json": true}));
    assert_eq!(bad_json["status"], "skipped");
    assert_eq!(bad_json["skipped"][0]["reason"], "unconfirmed_result");
    let (output, _) = sandbox.hook(&project, &[], &json!([]));
    assert_eq!(output.status.code(), Some(0));
    let (_, bad_patch) = sandbox.hook(
        &project,
        &[],
        &codex_patch_event("*** Begin Patch\n*** Update File: x.txt\n+x\n"),
    );
    assert_eq!(bad_patch["status"], "skipped");
    assert_eq!(bad_patch["skipped"][0]["reason"], "invalid_patch");
}

#[test]
fn ambiguous_missing_and_guarded_events_do_not_touch_other_instances() {
    let sandbox = Sandbox::new();
    let project = sandbox.project("multi");
    let shared = project.join("shared.txt");
    std::fs::write(&shared, "shared-old\n").unwrap();
    let first = sandbox.start_nvim("first.sock", &project, &[&shared]);
    let second = sandbox.start_nvim("second.sock", &project, &[&shared]);
    std::fs::write(&shared, "shared-new\n").unwrap();
    let (_, ambiguous) = sandbox.hook(&project, &[], &claude_event("Edit", &shared));
    assert_eq!(ambiguous["status"], "ambiguous_instance", "{ambiguous}");
    assert_eq!(ambiguous["results"][0]["status"], "skipped");
    assert_eq!(ambiguous["results"][0]["reason"], "ambiguous_instance");
    assert_eq!(first.buffer_lines(&shared), vec!["shared-old"]);
    assert_eq!(second.buffer_lines(&shared), vec!["shared-old"]);

    let empty_project = sandbox.project("empty");
    let empty_file = empty_project.join("empty.txt");
    std::fs::write(&empty_file, "old\n").unwrap();
    let (_, missing) = sandbox.hook(&empty_project, &[], &claude_event("Edit", &empty_file));
    assert_eq!(missing["status"], "no_instance", "{missing}");
    assert_eq!(missing["results"][0]["reason"], "no_instance");

    // Path guards: escaping symlink, relative traversal, temp artifact, directory.
    let guarded = sandbox.project("guarded");
    let inside = guarded.join("inside.txt");
    let outside_dir = sandbox.temp.path().join("outside-root");
    std::fs::create_dir_all(&outside_dir).unwrap();
    let outside = outside_dir.join("outside.txt");
    std::fs::write(&inside, "inside-old\n").unwrap();
    std::fs::write(&outside, "outside-old\n").unwrap();
    let symlink = guarded.join("link.txt");
    std::os::unix::fs::symlink(&outside, &symlink).unwrap();
    let temp_artifact = guarded.join(".nvim-mcp-tmp-session.txt");
    std::fs::write(&temp_artifact, "temp\n").unwrap();
    let directory = guarded.join("subdir");
    std::fs::create_dir_all(&directory).unwrap();
    let guarded_nvim = sandbox.start_nvim("guarded.sock", &guarded, &[&inside]);
    guarded_nvim.remote(&format!(
        "vim.fn.bufload(vim.fn.bufadd({})); vim.o.tabstop = 6",
        serde_json::to_string(&outside.to_string_lossy()).unwrap()
    ));
    std::fs::write(&inside, "inside-new\n").unwrap();
    std::fs::write(&outside, "outside-new\n").unwrap();

    let (_, escaped) = sandbox.hook(&guarded, &[], &claude_event("Edit", &symlink));
    assert_eq!(escaped["status"], "completed", "{escaped}");
    assert_eq!(result_for(&escaped, &symlink)["status"], "skipped");
    assert!(
        result_for(&escaped, &symlink)["reason"]
            .as_str()
            .unwrap()
            .contains("outside_project")
    );
    assert_eq!(
        result_for(&escaped, &symlink)["detail"]
            .as_str()
            .unwrap()
            .contains("symlink"),
        true
    );
    assert_eq!(guarded_nvim.buffer_lines(&outside), vec!["outside-old"]);
    assert!(!guarded_nvim.buffer_modified(&outside));

    let traversal = format!("../outside-root/outside.txt");
    let (_, traversal_report) =
        sandbox.hook(&guarded, &[], &claude_event("Edit", Path::new(&traversal)));
    assert_eq!(traversal_report["results"][0]["status"], "skipped");
    assert!(
        traversal_report["results"][0]["reason"]
            .as_str()
            .unwrap()
            .contains("outside_project")
    );
    let (_, temp_report) = sandbox.hook(&guarded, &[], &claude_event("Edit", &temp_artifact));
    assert_eq!(temp_report["results"][0]["status"], "skipped");
    assert_eq!(temp_report["results"][0]["reason"], "temporary_artifact");
    let (_, dir_report) = sandbox.hook(&guarded, &[], &claude_event("Edit", &directory));
    assert_eq!(dir_report["results"][0]["status"], "skipped");
    assert_eq!(dir_report["results"][0]["reason"], "not_regular_file");

    // Event-provided addresses/cwd never widen discovery; an unauthorized
    // sentinel socket receives no connection attempt.
    let sentinel_path = sandbox.temp.path().join("unauthorized.sock");
    let sentinel = std::os::unix::net::UnixListener::bind(&sentinel_path).unwrap();
    sentinel.set_nonblocking(true).unwrap();
    let event = json!({
        "hook_event_name": "PostToolUse",
        "tool_name": "Edit",
        "tool_input": { "file_path": inside.to_string_lossy() },
        "tool_response": { "success": true },
        "cwd": outside_dir.to_string_lossy(),
        "target": sentinel_path.to_string_lossy()
    });
    let (_, synced) = sandbox.hook(&guarded, &[], &event);
    assert_eq!(synced["status"], "completed", "{synced}");
    assert_eq!(result_for(&synced, &inside)["status"], "refreshed");
    assert_eq!(guarded_nvim.buffer_lines(&inside), vec!["inside-new"]);
    let accept = sentinel.accept();
    assert!(
        accept.is_err(),
        "event advisory address must not be contacted"
    );
    assert_eq!(accept.unwrap_err().kind(), std::io::ErrorKind::WouldBlock);
    assert_eq!(guarded_nvim.current_state()["tabstop"], 6);

    // A hanging target hits the hook deadline without touching the real editor.
    std::fs::write(&inside, "inside-newer\n").unwrap();
    let (output, timed_out) = sandbox.hook(
        &guarded,
        &[
            "--target",
            sentinel_path.to_str().unwrap(),
            "--timeout-ms",
            "150",
        ],
        &claude_event("Edit", &inside),
    );
    assert_eq!(output.status.code(), Some(0), "hook must not fail the host");
    assert_eq!(timed_out["status"], "timeout", "{timed_out}");
    assert_eq!(timed_out["results"][0]["reason"], "timeout");
    assert_eq!(
        guarded_nvim.buffer_lines(&inside),
        vec!["inside-new"],
        "timeout must not refresh the unrelated real instance"
    );
    assert_eq!(guarded_nvim.current_state()["tabstop"], 6);
}

#[test]
fn hook_marks_are_opt_in_verified_deduplicated_and_budgeted() {
    let sandbox = Sandbox::new();
    let project = sandbox.project("marks");
    let file = project.join("marks.txt");
    std::fs::write(&file, "old\n").unwrap();
    let nvim = sandbox.start_nvim("marks.sock", &project, &[&file]);

    // Default hook run creates no review marks.
    std::fs::write(&file, "new\n").unwrap();
    let (_, plain) = sandbox.hook(&project, &[], &claude_event("Edit", &file));
    assert_eq!(plain["status"], "completed", "{plain}");
    assert!(plain["results"][0].get("mark_batch_id").is_none());
    assert_eq!(nvim.extmark_count(&file), 0);

    // Opt-in with matching old/new content attributes the diff to the agent.
    std::fs::write(&file, "agent-new\n").unwrap();
    let verified_event = json!({
        "hook_event_name": "PostToolUse",
        "tool_name": "Edit",
        "tool_input": {
            "file_path": file.to_string_lossy(),
            "old_string": "new",
            "new_string": "agent-new"
        },
        "tool_response": { "success": true }
    });
    let (_, verified) = sandbox.hook(&project, &["--marks"], &verified_event);
    assert_eq!(verified["status"], "completed", "{verified}");
    let result = &verified["results"][0];
    assert_eq!(result["status"], "refreshed");
    assert_eq!(result["attribution"], "agent");
    assert_eq!(result["mark_attribution"], "agent");
    assert_eq!(result["marks_created"], 1);
    assert_eq!(result["mark_counts"]["changed"], 1);
    assert!(result["mark_batch_id"].as_u64().is_some());
    assert_eq!(nvim.extmark_count(&file), 1);

    // Duplicate event is unchanged and creates no additional marks.
    let (_, duplicate) = sandbox.hook(&project, &["--marks"], &verified_event);
    assert_eq!(duplicate["results"][0]["status"], "unchanged");
    assert_eq!(nvim.extmark_count(&file), 1);

    // Path-only event (no verifiable old/new content) is external attribution.
    std::fs::write(&file, "external-change\n").unwrap();
    let (_, path_only) = sandbox.hook(&project, &["--review-marks"], &claude_event("Edit", &file));
    let result = &path_only["results"][0];
    assert_eq!(result["status"], "refreshed");
    assert_eq!(result["attribution"], "external");
    assert_eq!(result["mark_attribution"], "external");
    assert_eq!(result["marks_created"], 1);
    assert_eq!(nvim.extmark_count(&file), 2);

    // Over-budget diff refreshes the buffer but skips marks.
    let big = project.join("big.txt");
    let old_lines: Vec<String> = (0..600).map(|index| format!("old-{index}")).collect();
    std::fs::write(&big, old_lines.join("\n") + "\n").unwrap();
    let big_json = serde_json::to_string(&big.to_string_lossy()).unwrap();
    nvim.remote(&format!("vim.fn.bufload(vim.fn.bufadd({big_json}))"));
    let new_lines: Vec<String> = (0..600).map(|index| format!("new-{index}")).collect();
    std::fs::write(&big, new_lines.join("\n") + "\n").unwrap();
    let (_, budget) = sandbox.hook(&project, &["--marks"], &claude_event("Edit", &big));
    let result = &budget["results"][0];
    assert_eq!(result["status"], "refreshed", "{budget}");
    assert_eq!(result["marks_skipped_reason"], "diff_budget_exceeded");
    assert_eq!(result["marks_created"], 0);
    assert_eq!(nvim.extmark_count(&big), 0);
}

#[test]
fn open_shows_files_without_stealing_focus_and_reports_failures() {
    let sandbox = Sandbox::new();
    let project = sandbox.project("open");
    let first = project.join("first.txt");
    let second = project.join("second.txt");
    std::fs::write(&first, "first\n").unwrap();
    std::fs::write(&second, "second-a\nsecond-b\n").unwrap();
    let nvim = sandbox.start_nvim("open.sock", &project, &[&first]);
    nvim.remote(&format!(
        "vim.api.nvim_buf_set_lines(0, 0, -1, false, {{'unsaved'}})"
    ));
    let before = nvim.current_state();

    let output = sandbox.run(
        &project,
        &[
            "open",
            "--project",
            project.to_str().unwrap(),
            "--line",
            "1",
            "--column",
            "0",
            second.to_str().unwrap(),
        ],
        None,
    );
    assert!(
        output.status.success(),
        "open failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["status"], "completed", "{report}");
    assert_eq!(report["results"][0]["status"], "shown");
    assert_eq!(report["results"][0]["line"], 1);
    assert_eq!(report["results"][0]["focus_preserved"], true);
    let after = nvim.current_state();
    assert_eq!(after["win"], before["win"]);
    assert_eq!(
        after["buf"], before["buf"],
        "focus must stay on the edited buffer"
    );
    assert_eq!(after["cursor"], before["cursor"]);
    assert_eq!(after["wins"], before["wins"].as_u64().unwrap() + 1);
    let shown = nvim.remote(&format!(
        "return vim.json.encode(vim.tbl_contains(vim.tbl_map(function(w) return vim.api.nvim_buf_get_name(vim.api.nvim_win_get_buf(w)) end, vim.api.nvim_tabpage_list_wins(0)), {}))",
        serde_json::to_string(&second.to_string_lossy()).unwrap()
    ));
    assert_eq!(shown, true);

    let missing = project.join("missing.txt");
    let output = sandbox.run(
        &project,
        &[
            "open",
            "--project",
            project.to_str().unwrap(),
            missing.to_str().unwrap(),
        ],
        None,
    );
    assert_eq!(
        output.status.code(),
        Some(1),
        "manual command failure exits nonzero"
    );
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["status"], "error");
    assert_eq!(report["results"][0]["status"], "error");
    assert_eq!(report["results"][0]["reason"], "missing_file");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("open failed"), "{stderr}");
}
