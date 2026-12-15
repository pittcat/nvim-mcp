use std::{
    fs,
    path::Path,
    process::{Command, Output},
};

const BIN: &str = env!("CARGO_BIN_EXE_nvim-mcp");

fn run(args: &[&str], home: &Path) -> Output {
    Command::new(BIN)
        .args(args)
        .env("HOME", home)
        .env("XDG_CONFIG_HOME", home.join("config"))
        .env("XDG_DATA_HOME", home.join("data"))
        .output()
        .expect("run nvim-mcp")
}

fn stdout(output: &Output) -> String {
    String::from_utf8(output.stdout.clone()).unwrap()
}

fn stderr(output: &Output) -> String {
    String::from_utf8(output.stderr.clone()).unwrap()
}

fn assert_success(output: &Output) {
    assert!(
        output.status.success(),
        "status: {:?}\nstderr: {}",
        output.status,
        stderr(output)
    );
}

#[test]
fn top_level_help_has_copyable_examples() {
    let temp = tempfile::TempDir::new().unwrap();
    let output = run(&["--help"], temp.path());
    assert_success(&output);
    let text = stdout(&output);
    for expected in [
        "nvim-mcp skills list",
        "nvim-mcp skills install --dir \"$HOME/.agents/skills\"",
        "nvim-mcp skills install nvim-debug --dir \"$HOME/.claude/skills\" --dry-run",
        "codex mcp add nvim -- nvim-mcp --connect auto",
        "claude mcp add --transport stdio --scope local nvim -- nvim-mcp --connect auto",
        "nvim-mcp skills install --help",
        "nvim-mcp setup --help",
    ] {
        assert!(text.contains(expected), "help lacks: {expected}\n{text}");
    }
}

#[test]
fn help_commands_are_parseable() {
    let temp = tempfile::TempDir::new().unwrap();
    let output = run(&["--help"], temp.path());
    assert_success(&output);
    let text = stdout(&output);
    let mut commands = 0;
    for line in text.lines() {
        let line = line.trim();
        if !line.starts_with("nvim-mcp ") {
            continue;
        }
        let mut args: Vec<String> = line
            .split_whitespace()
            .skip(1)
            .map(str::to_string)
            .collect();
        args.push("--help".to_string());
        let borrowed: Vec<&str> = args.iter().map(String::as_str).collect();
        let parsed = run(&borrowed, temp.path());
        assert!(
            parsed.status.success(),
            "help command does not parse: {line}\n{}",
            stderr(&parsed)
        );
        commands += 1;
    }
    assert!(commands >= 3, "no nvim-mcp commands found in help");
}

#[test]
fn install_help_explains_custom_directory_and_preview() {
    let temp = tempfile::TempDir::new().unwrap();
    let output = run(&["skills", "install", "--help"], temp.path());
    assert_success(&output);
    let text = stdout(&output);
    assert!(
        text.contains("nvim-mcp skills install nvim-debug --dir \"./my skills\""),
        "{text}"
    );
    assert!(text.contains("--dry-run"));
    assert!(text.contains("--force"));
    assert!(text.contains("client must be able to discover"));
    assert!(text.contains("never edits client configuration"));
}

#[test]
fn setup_prints_the_embedded_offline_guide() {
    let temp = tempfile::TempDir::new().unwrap();
    for args in [vec!["setup"], vec!["setup", "--help"]] {
        let output = run(&args, temp.path());
        assert_success(&output);
        let text = stdout(&output);
        assert!(text.contains("Offline setup guide"), "{text}");
        assert!(text.contains("codex mcp add"), "{text}");
        assert!(text.contains("claude mcp add"), "{text}");
        assert!(text.contains("debug_get_environment"), "{text}");
        assert!(text.contains("connection list"), "{text}");
    }
}

#[test]
fn management_commands_reject_service_arguments() {
    let temp = tempfile::TempDir::new().unwrap();
    for args in [
        vec!["--http-port", "8080", "skills", "list"],
        vec!["--connect", "auto", "setup"],
        vec!["--log-file", "x.log", "skills", "list"],
        vec!["--http-host", "0.0.0.0", "setup"],
    ] {
        let output = run(&args, temp.path());
        assert!(!output.status.success(), "accepted: {args:?}");
        assert!(
            stderr(&output).contains("cannot be used with a management subcommand"),
            "missing explanation: {}",
            stderr(&output)
        );
        assert!(stdout(&output).is_empty());
    }
}

#[test]
fn install_requires_a_directory() {
    let temp = tempfile::TempDir::new().unwrap();
    let output = run(&["skills", "install"], temp.path());
    assert!(!output.status.success());
    assert!(stderr(&output).contains("--dir"), "{}", stderr(&output));
}

#[test]
fn dry_run_installs_and_writes_nothing() {
    let temp = tempfile::TempDir::new().unwrap();
    let target = temp.path().join("skills").join("中文 目录");
    let target_str = target.to_string_lossy().into_owned();
    let output = run(
        &["skills", "install", "--dir", &target_str, "--dry-run"],
        temp.path(),
    );
    assert_success(&output);
    let text = stdout(&output);
    assert!(text.contains("create"), "{text}");
    assert!(text.contains("dry run: no files written"), "{text}");
    assert!(text.contains("summary: "), "{text}");
    assert!(!target.exists(), "dry run created {}", target.display());

    let single = run(
        &[
            "skills",
            "install",
            "nvim-debug",
            "--dir",
            &target_str,
            "--dry-run",
        ],
        temp.path(),
    );
    assert_success(&single);
    assert!(!target.exists());
}

#[test]
fn relative_directory_is_accepted() {
    let temp = tempfile::TempDir::new().unwrap();
    let output = Command::new(BIN)
        .args(["skills", "install", "nvim-mcp", "--dir", "relative skills"])
        .current_dir(temp.path())
        .env("HOME", temp.path())
        .output()
        .expect("run install");
    assert_success(&output);
    assert!(
        temp.path()
            .join("relative skills")
            .join("nvim-mcp")
            .join("SKILL.md")
            .is_file()
    );
}

#[test]
fn version_still_reports_build_information() {
    let temp = tempfile::TempDir::new().unwrap();
    let output = run(&["--version"], temp.path());
    assert_success(&output);
    let text = stdout(&output);
    assert!(text.contains("nvim-mcp"), "{text}");
    assert!(text.contains("sha:"), "{text}");
}

#[test]
fn management_commands_do_not_create_client_configuration() {
    let temp = tempfile::TempDir::new().unwrap();
    let home = temp.path().join("home");
    fs::create_dir(&home).unwrap();
    for args in [vec!["skills", "list"], vec!["setup"]] {
        assert_success(&run(&args, &home));
    }
    for path in [
        home.join(".codex"),
        home.join(".claude"),
        home.join(".claude.json"),
        home.join(".config"),
    ] {
        assert!(!path.exists(), "created client config {}", path.display());
    }
}

#[test]
fn unknown_skill_and_path_like_name_fail() {
    let temp = tempfile::TempDir::new().unwrap();
    let target = temp.path().join("skills");
    let target_str = target.to_string_lossy().into_owned();
    for name in ["not-a-skill", "../escape"] {
        let output = run(
            &["skills", "install", name, "--dir", &target_str, "--dry-run"],
            temp.path(),
        );
        assert!(!output.status.success(), "accepted {name}");
        assert!(!target.exists());
    }
}
