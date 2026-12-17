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
        let mut args = split_command(line);
        assert_eq!(args.first().map(String::as_str), Some("nvim-mcp"));
        args.remove(0);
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

fn split_command(line: &str) -> Vec<String> {
    let mut args = Vec::new();
    let mut current = String::new();
    let mut quoted = false;
    let mut started = false;
    for character in line.chars() {
        match character {
            '"' => {
                quoted = !quoted;
                started = true;
            }
            character if character.is_whitespace() && !quoted => {
                if started {
                    args.push(std::mem::take(&mut current));
                    started = false;
                }
            }
            character => {
                current.push(character);
                started = true;
            }
        }
    }
    if started {
        args.push(current);
    }
    args
}

#[test]
fn help_install_examples_run_in_an_isolated_home() {
    let temp = tempfile::TempDir::new().unwrap();
    let home = temp.path().join("home");
    fs::create_dir(&home).unwrap();
    let sentinel = home.join(".codex");
    fs::create_dir(&sentinel).unwrap();
    let sentinel_file = sentinel.join("config.toml");
    fs::write(&sentinel_file, "keep\n").unwrap();
    let before = fs::metadata(&sentinel_file).unwrap().modified().unwrap();

    let help = run(&["--help"], &home);
    assert_success(&help);
    let text = stdout(&help);
    let mut installs = 0;
    for line in text.lines() {
        let line = line.trim();
        if !line.starts_with("nvim-mcp skills install ") {
            continue;
        }
        let expanded = line.replace("$HOME", &home.to_string_lossy());
        let mut args = split_command(&expanded);
        assert_eq!(args.first().map(String::as_str), Some("nvim-mcp"));
        args.remove(0);
        let borrowed: Vec<&str> = args.iter().map(String::as_str).collect();
        let output = run(&borrowed, &home);
        assert_success(&output);
        installs += 1;
    }
    assert!(installs >= 2, "no install examples in help");
    assert!(
        home.join(".agents")
            .join("skills")
            .join("nvim-context")
            .join("SKILL.md")
            .is_file()
    );
    assert!(!home.join(".claude").exists(), "dry run wrote to .claude");
    assert_eq!(fs::read_to_string(&sentinel_file).unwrap(), "keep\n");
    assert_eq!(
        fs::metadata(&sentinel_file).unwrap().modified().unwrap(),
        before,
        "an install example touched client configuration"
    );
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
        assert!(text.contains("mini.test"), "{text}");
        assert!(text.contains("NVIM_PLUGIN_DEPS"), "{text}");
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
        vec!["--log-level", "debug", "skills", "list"],
        vec!["--log-level", "warn", "setup"],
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

    let target = temp.path().join("blocked");
    let target_str = target.to_string_lossy().into_owned();
    for args in [
        vec![
            "--log-level",
            "warn",
            "skills",
            "install",
            "--dir",
            target_str.as_str(),
        ],
        vec![
            "--log-level",
            "debug",
            "skills",
            "install",
            "--dir",
            target_str.as_str(),
            "--dry-run",
        ],
    ] {
        let output = run(&args, temp.path());
        assert!(!output.status.success(), "accepted: {args:?}");
        assert!(
            stderr(&output).contains("cannot be used with a management subcommand"),
            "{}",
            stderr(&output)
        );
        assert!(stdout(&output).is_empty());
        assert!(!target.exists(), "install ran despite {}", args.join(" "));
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
    let codex = home.join(".codex");
    fs::create_dir(&codex).unwrap();
    let sentinel = codex.join("config.toml");
    fs::write(&sentinel, "keep\n").unwrap();
    let before = fs::metadata(&sentinel).unwrap().modified().unwrap();

    for args in [vec!["skills", "list"], vec!["setup"]] {
        assert_success(&run(&args, &home));
    }
    let target = temp.path().join("installed");
    assert_success(&run(
        &["skills", "install", "--dir", target.to_str().unwrap()],
        &home,
    ));

    for path in [
        home.join(".claude"),
        home.join(".claude.json"),
        home.join(".config"),
    ] {
        assert!(!path.exists(), "created client config {}", path.display());
    }
    assert_eq!(fs::read_to_string(&sentinel).unwrap(), "keep\n");
    assert_eq!(
        fs::metadata(&sentinel).unwrap().modified().unwrap(),
        before,
        "a management command touched client configuration"
    );
    assert!(target.join("nvim-mcp").join("SKILL.md").is_file());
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
