mod skills;

use std::{path::PathBuf, str::FromStr, sync::OnceLock};

use clap::{Args, Parser, Subcommand};
use hyper::{Request, body::Incoming, service::service_fn};
use hyper_util::{
    rt::{TokioExecutor, TokioIo},
    server::conn::auto::Builder,
    service::TowerToHyperService,
};
use rmcp::{
    ServiceExt,
    transport::{
        StreamableHttpServerConfig, StreamableHttpService, stdio,
        streamable_http_server::session::local::{LocalSessionManager, SessionConfig},
    },
};
use tracing::{error, info, warn};

use nvim_mcp::{
    NeovimMcpServer, SelectionCriteria, SelectionResolution, TargetKind,
    auto_connect_current_project_targets, auto_connect_single_target, buffer_summary,
    classify_target, http_transport, list_instances,
    logging::init_logging,
    monitor::MonitorEvent,
    monitor::MonitorOptions,
    monitor::WatchRunner,
    resolve_instances,
    surface::{HookReport, OpenReport, SkipRecord, SurfaceOptions, handle_hook, open_files},
};
use skills::{INSTALL_AFTER_HELP, SETUP_GUIDE, SKILLS_LONG_HELP, TOP_LEVEL_LONG_HELP};

static LONG_VERSION: OnceLock<String> = OnceLock::new();

fn long_version() -> &'static str {
    LONG_VERSION
        .get_or_init(|| {
            // This closure is executed only once, on the first call to get_or_init
            let dirty = if env!("GIT_DIRTY") == "true" {
                "[dirty]"
            } else {
                ""
            };
            format!(
                "{} (sha:{:?}, build_time:{:?}){}",
                env!("CARGO_PKG_VERSION"),
                env!("GIT_COMMIT_SHA"),
                env!("BUILT_TIME_UTC"),
                dirty
            )
        })
        .as_str()
}

#[derive(Clone, Debug)]
enum ConnectBehavior {
    Manual,
    Auto,
    SpecificTarget(String),
}

impl std::fmt::Display for ConnectBehavior {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ConnectBehavior::Manual => write!(f, "manual"),
            ConnectBehavior::Auto => write!(f, "auto"),
            ConnectBehavior::SpecificTarget(target) => write!(f, "{}", target),
        }
    }
}

impl FromStr for ConnectBehavior {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "manual" => Ok(ConnectBehavior::Manual),
            "auto" => Ok(ConnectBehavior::Auto),
            target => match classify_target(target) {
                // A TCP address (IPv4 or bracketed IPv6 with a port) is valid
                // as-is; the connection attempt reports whether it is live.
                TargetKind::Tcp => Ok(ConnectBehavior::SpecificTarget(target.to_string())),
                // A path target must be an absolute socket/pipe path whose
                // parent directory exists.
                TargetKind::Path => {
                    let path = std::path::Path::new(target);
                    if path.is_absolute()
                        && (path.exists() || path.parent().is_some_and(|p| p.exists()))
                    {
                        Ok(ConnectBehavior::SpecificTarget(target.to_string()))
                    } else {
                        Err(format!(
                            "Invalid target: '{}'. Must be 'manual', 'auto', TCP address (e.g., '127.0.0.1:6666'), or absolute socket path",
                            target
                        ))
                    }
                }
            },
        }
    }
}

#[derive(Parser)]
#[command(version, long_version=long_version(), about = "MCP server for Neovim", long_about = TOP_LEVEL_LONG_HELP)]
struct Cli {
    #[command(subcommand)]
    command: Option<Commands>,

    /// Path to the log file. If not specified, logs to stderr
    #[arg(long)]
    log_file: Option<PathBuf>,

    /// Log level (trace, debug, info, warn, error; default: debug)
    #[arg(long)]
    log_level: Option<String>,

    /// Enable HTTP server mode on the specified port
    #[arg(long)]
    http_port: Option<u16>,

    /// HTTP server bind address (default: 127.0.0.1)
    #[arg(long)]
    http_host: Option<String>,

    /// Connection mode: 'manual', 'auto', or specific target (TCP address/socket path)
    #[arg(long)]
    connect: Option<ConnectBehavior>,

    /// Locally allow guarded automatic dismissal of confirmed hit-enter prompts
    /// (still requires the opt-in interaction=auto_dismiss request and a local
    /// target plugin grant; disabled by default). Also read from
    /// NVIM_MCP_PROMPT_AUTO_DISMISS=1.
    #[arg(long)]
    allow_prompt_auto_dismiss: bool,

    /// Restrict tool discovery and direct calls to a named tool group
    /// (supported: diagnostics). Repeat or comma-separate values.
    #[arg(long = "tool-group", value_delimiter = ',')]
    tool_group: Vec<String>,
}

impl Cli {
    fn effective_log_level(&self) -> &str {
        self.log_level.as_deref().unwrap_or("debug")
    }
}

#[derive(Subcommand)]
enum Commands {
    /// List and install the bundled agent skills
    #[command(long_about = SKILLS_LONG_HELP)]
    Skills {
        #[command(subcommand)]
        command: SkillsCommand,
    },
    /// Print the offline setup guide for Neovim and MCP clients
    #[command(long_about = SETUP_GUIDE)]
    Setup,
    /// Discover, inspect and check Neovim instances
    Instances {
        #[command(subcommand)]
        command: InstancesCommand,
    },
    /// Show explicit files in the unique project Neovim instance without stealing focus
    Open(OpenArgs),
    /// Synchronize externally edited files after a client hook event on stdin
    Hook(HookArgs),
}

#[derive(Args)]
struct OpenArgs {
    /// Project root limiting instance discovery
    #[arg(long)]
    project: Option<PathBuf>,
    /// Explicit instance address instead of project discovery
    #[arg(long)]
    target: Option<String>,
    /// Explicit instance PID instead of project discovery
    #[arg(long)]
    pid: Option<u64>,
    /// Zero-based line to show
    #[arg(long, default_value_t = 0)]
    line: u64,
    /// Zero-based UTF-8 byte column to show
    #[arg(long, default_value_t = 0)]
    column: u64,
    /// Deadline in milliseconds for the whole operation
    #[arg(long, default_value_t = 5000)]
    timeout_ms: u64,
    /// Files to show in the editor
    #[arg(value_name = "FILE", required = true)]
    files: Vec<PathBuf>,
}

#[derive(Args)]
struct HookArgs {
    /// Project root limiting discovery and event paths
    #[arg(long)]
    project: Option<PathBuf>,
    /// Explicit instance address instead of project discovery
    #[arg(long)]
    target: Option<String>,
    /// Explicit instance PID instead of project discovery
    #[arg(long)]
    pid: Option<u64>,
    /// Deadline in milliseconds; hook output reports timeout instead of blocking
    #[arg(long, default_value_t = 2000)]
    timeout_ms: u64,
    /// Opt in to review marks for refreshed buffers
    #[arg(long, alias = "review-marks")]
    marks: bool,
}

#[derive(Subcommand)]
enum InstancesCommand {
    /// List verified instances (current project by default)
    List(InstancesListArgs),
    /// Inspect one verified instance
    Inspect(InstancesInspectArgs),
    /// Report reachability of verified instances
    Status(InstancesStatusArgs),
    /// Watch instances and print changes until interrupted
    Watch(InstancesWatchArgs),
}

#[derive(Args)]
struct InstancesListArgs {
    /// Include instances from every project
    #[arg(long)]
    all: bool,
    /// Emit machine-readable JSON on stdout
    #[arg(long)]
    json: bool,
}

#[derive(Args)]
#[command(group(
    clap::ArgGroup::new("selector")
        .required(true)
        .multiple(true)
        .args(["pid", "target", "project", "file"])
))]
struct InstancesInspectArgs {
    /// Match the instance's reported process ID
    #[arg(long)]
    pid: Option<u64>,
    /// Match an exact address
    #[arg(long)]
    target: Option<String>,
    /// Match a project root or a subdirectory of it
    #[arg(long)]
    project: Option<String>,
    /// Require this file to be loaded (never opened)
    #[arg(long)]
    file: Option<String>,
    /// Emit machine-readable JSON on stdout
    #[arg(long)]
    json: bool,
}

#[derive(Args)]
struct InstancesStatusArgs {
    /// Emit machine-readable JSON on stdout
    #[arg(long)]
    json: bool,
}

#[derive(Args)]
struct InstancesWatchArgs {
    /// Include instances from every project
    #[arg(long)]
    all: bool,
    /// Emit one JSON event per line on stdout
    #[arg(long)]
    json: bool,
    /// Milliseconds between observation rounds
    #[arg(long, value_name = "MS", default_value_t = 1000)]
    interval_ms: u64,
}

#[derive(Subcommand)]
enum SkillsCommand {
    /// List the bundled skills and their purpose
    List,
    /// Install skill files into a directory
    #[command(after_help = INSTALL_AFTER_HELP)]
    Install(InstallArgs),
}

#[derive(Args)]
struct InstallArgs {
    /// Skill names to install; omit to install all nine
    #[arg(value_name = "NAME")]
    names: Vec<String>,

    /// Target skills directory (required)
    #[arg(long, value_name = "DIR", required = true)]
    dir: PathBuf,

    /// Show the plan without writing anything
    #[arg(long)]
    dry_run: bool,

    /// Replace conflicting files of the selected skills
    #[arg(long)]
    force: bool,
}

#[tokio::main]
async fn main() -> std::process::ExitCode {
    match run().await {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("Error: {error}");
            std::process::ExitCode::FAILURE
        }
    }
}

async fn run() -> Result<(), Box<dyn std::error::Error>> {
    let cli = Cli::parse();

    // Management subcommands never start the server. Reject explicit service
    // arguments so a mixed invocation cannot look like both actions ran.
    if let Some(command) = cli.command {
        if cli.log_file.is_some()
            || cli.log_level.is_some()
            || cli.http_port.is_some()
            || cli.http_host.is_some()
            || cli.connect.is_some()
            || !cli.tool_group.is_empty()
        {
            return Err(
                "--log-file, --log-level, --http-port, --http-host, --connect and --tool-group cannot be used with a management subcommand"
                    .into(),
            );
        }
        match command {
            Commands::Skills { command } => run_skills(command)?,
            Commands::Setup => print!("{SETUP_GUIDE}"),
            Commands::Instances { command } => run_instances(command).await?,
            Commands::Open(args) => run_open(args).await?,
            Commands::Hook(args) => run_hook(args).await?,
        }
        return Ok(());
    }

    // HTTP mode always initializes logging (stderr by default, or the
    // requested file). Stdio mode initializes logging only when a log file is
    // requested, and keeps stdout reserved for MCP protocol frames. The guard
    // stays alive until `run` returns so file writes are flushed on exit.
    let _guard = if cli.http_port.is_some() || cli.log_file.is_some() {
        init_logging(cli.log_file.as_ref(), cli.effective_log_level())?
    } else {
        None
    };

    info!("Starting nvim-mcp v{}", long_version());

    let result = run_server(cli).await;
    if let Err(error) = &result {
        error!("Server error: {}", error);
    }

    result
}

fn run_skills(command: SkillsCommand) -> Result<(), Box<dyn std::error::Error>> {
    match command {
        SkillsCommand::List => {
            for skill in skills::catalog::SKILLS {
                println!("{}\t{}", skill.name, skill.summary);
            }
            Ok(())
        }
        SkillsCommand::Install(args) => run_install(args),
    }
}

fn run_install(args: InstallArgs) -> Result<(), Box<dyn std::error::Error>> {
    let plan = skills::install::plan(&args.names, &args.dir)?;
    print!("{}", skills::install::render_plan(&plan, args.force));

    if plan.blocking_conflict(args.force).is_some() {
        return Err(skills::install::InstallError::Conflicts {
            dir: plan.dir.clone(),
            conflicts: plan.conflicts.clone(),
        }
        .into());
    }

    if args.dry_run {
        println!("dry run: no files written");
        return Ok(());
    }

    let report = skills::install::execute(&plan, args.force);
    print!("{}", skills::install::render_report(&report));

    if let Some(failure) = report.failure {
        return Err(format!(
            "installation failed at {}: {}",
            failure.path.display(),
            failure.message
        )
        .into());
    }
    Ok(())
}

async fn run_open(args: OpenArgs) -> Result<(), Box<dyn std::error::Error>> {
    let options = SurfaceOptions {
        project: args.project,
        target: args.target,
        pid: args.pid,
        timeout: std::time::Duration::from_millis(args.timeout_ms.max(1)),
        marks: false,
    };
    let report: OpenReport = open_files(&options, &args.files, args.line, args.column).await;
    println!("{}", serde_json::to_string_pretty(&report)?);
    if report.status != "completed" {
        return Err(format!("open failed: {}", report.status).into());
    }
    Ok(())
}

async fn run_hook(args: HookArgs) -> Result<(), Box<dyn std::error::Error>> {
    use tokio::io::AsyncReadExt;
    let options = SurfaceOptions {
        project: args.project,
        target: args.target,
        pid: args.pid,
        timeout: std::time::Duration::from_millis(args.timeout_ms.max(1)),
        marks: args.marks,
    };
    let mut input = String::new();
    let mut stdin = tokio::io::stdin().take(1024 * 1024 + 1);
    let report: HookReport = match stdin.read_to_string(&mut input).await {
        Ok(_) => handle_hook(&options, &input).await,
        Err(error) => HookReport {
            status: "skipped".to_string(),
            client: "unknown".to_string(),
            skipped: vec![SkipRecord {
                path: None,
                reason: "stdin_read_failed".to_string(),
                detail: Some(error.to_string()),
            }],
            ..Default::default()
        },
    };
    println!("{}", serde_json::to_string_pretty(&report)?);
    Ok(())
}

async fn run_instances(command: InstancesCommand) -> Result<(), Box<dyn std::error::Error>> {
    match command {
        InstancesCommand::List(args) => {
            let list = list_instances(args.all).await;
            if args.json {
                println!("{}", serde_json::to_string_pretty(&list)?);
            } else {
                render_instance_list(&list);
            }
            for warning in &list.warnings {
                eprintln!("warning: {warning}");
            }
            Ok(())
        }
        InstancesCommand::Inspect(args) => {
            let criteria = SelectionCriteria {
                pid: args.pid,
                target: args.target,
                project: args.project,
                file: args.file,
            };
            let report = resolve_instances(&criteria, false).await;
            for warning in &report.warnings {
                eprintln!("warning: {warning}");
            }
            match report.resolution {
                SelectionResolution::Unique(facts) => {
                    let (buffers, buffer_warning) = buffer_summary(&facts.instance.target).await;
                    if let Some(warning) = &buffer_warning {
                        eprintln!("warning: {warning}");
                    }
                    if args.json {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&serde_json::json!({
                                "status": "unique",
                                "instance": facts.instance,
                                "buffers": buffers,
                                "complete": report.complete,
                            }))?
                        );
                    } else {
                        println!(
                            "pid: {}",
                            facts
                                .instance
                                .identity
                                .pid
                                .map(|pid| pid.to_string())
                                .unwrap_or_else(|| "-".to_string())
                        );
                        println!("target: {}", facts.instance.target);
                        println!("source: {}", facts.instance.source.as_str());
                        println!(
                            "project: {}",
                            facts.instance.project_root.as_deref().unwrap_or("-")
                        );
                        println!(
                            "cwd: {}",
                            facts.instance.identity.cwd.as_deref().unwrap_or("-")
                        );
                        println!(
                            "servername: {}",
                            facts.instance.identity.servername.as_deref().unwrap_or("-")
                        );
                        println!(
                            "version: {}",
                            facts.instance.identity.version.as_deref().unwrap_or("-")
                        );
                        if !facts.instance.aliases.is_empty() {
                            println!("aliases: {}", facts.instance.aliases.join(", "));
                        }
                        println!(
                            "buffers ({} loaded{}):",
                            buffers.total,
                            if buffers.truncated { ", truncated" } else { "" }
                        );
                        for buffer in &buffers.loaded {
                            println!("  {buffer}");
                        }
                    }
                    Ok(())
                }
                SelectionResolution::Ambiguous(candidates) => {
                    let mut message = String::from("instance selection is ambiguous; candidates:");
                    for candidate in candidates {
                        message.push_str(&format!(
                            "\n  pid={} target={}",
                            candidate
                                .identity
                                .pid
                                .map(|pid| pid.to_string())
                                .unwrap_or_else(|| "-".to_string()),
                            candidate.target
                        ));
                    }
                    Err(message.into())
                }
                SelectionResolution::NotFound { reason } => Err(reason.into()),
            }
        }
        InstancesCommand::Status(args) => {
            let list = list_instances(false).await;
            if args.json {
                let instances: Vec<_> = list
                    .instances
                    .iter()
                    .map(|instance| {
                        serde_json::json!({
                            "reachable": true,
                            "pid": instance.pid,
                            "target": instance.target,
                            "project": instance.project_root,
                        })
                    })
                    .collect();
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "instances": instances,
                        "warnings": list.warnings,
                        "complete": list.complete,
                    }))?
                );
            } else {
                render_instance_list(&list);
            }
            for warning in &list.warnings {
                eprintln!("warning: {warning}");
            }
            Ok(())
        }
        InstancesCommand::Watch(args) => run_instances_watch(args).await,
    }
}

async fn run_instances_watch(args: InstancesWatchArgs) -> Result<(), Box<dyn std::error::Error>> {
    use std::io::Write;

    let options = MonitorOptions {
        all_projects: args.all,
        project_root: if args.all {
            None
        } else {
            Some(nvim_mcp::current_project_root())
        },
        ..Default::default()
    };
    let mut runner = WatchRunner::new(options);
    let interval = std::time::Duration::from_millis(args.interval_ms.max(1));

    loop {
        for event in runner.next_events().await {
            if args.json {
                println!("{}", serde_json::to_string(&event)?);
            } else {
                render_monitor_event(&event);
            }
        }
        std::io::stdout().flush()?;
        tokio::select! {
            _ = tokio::signal::ctrl_c() => break,
            _ = tokio::time::sleep(interval) => {}
        }
    }
    Ok(())
}

fn render_monitor_event(event: &MonitorEvent) {
    match event {
        MonitorEvent::Snapshot {
            instances,
            warnings,
            complete,
        } => {
            println!(
                "snapshot ({} instance{}{}):",
                instances.len(),
                if instances.len() == 1 { "" } else { "s" },
                if *complete { "" } else { ", incomplete" }
            );
            for instance in instances {
                println!(
                    "  pid={} target={} project={} status={}",
                    instance
                        .pid
                        .map(|pid| pid.to_string())
                        .unwrap_or_else(|| "-".to_string()),
                    instance.target,
                    instance.project_root.as_deref().unwrap_or("-"),
                    match instance.status {
                        nvim_mcp::monitor::SnapshotStatus::Alive => "alive",
                        nvim_mcp::monitor::SnapshotStatus::Unresponsive => "unresponsive",
                    }
                );
            }
            for warning in warnings {
                eprintln!("warning: {warning}");
            }
        }
        MonitorEvent::Appeared { instance } => {
            println!(
                "appeared pid={} target={} project={}",
                instance
                    .pid
                    .map(|pid| pid.to_string())
                    .unwrap_or_else(|| "-".to_string()),
                instance.target,
                instance.project_root.as_deref().unwrap_or("-")
            );
        }
        MonitorEvent::Departed {
            id,
            pid,
            target,
            reason,
            ..
        } => {
            println!(
                "departed id={id} pid={} target={target} reason={}",
                pid.map(|pid| pid.to_string())
                    .unwrap_or_else(|| "-".to_string()),
                match reason {
                    nvim_mcp::monitor::DepartReason::Gone => "gone",
                    nvim_mcp::monitor::DepartReason::Replaced => "replaced",
                }
            );
        }
        MonitorEvent::ContextChanged {
            key,
            pid,
            before,
            after,
        } => {
            println!(
                "context_changed key={key} pid={} target={} -> {}",
                pid.map(|pid| pid.to_string())
                    .unwrap_or_else(|| "-".to_string()),
                before.target,
                after.target
            );
        }
        MonitorEvent::Recovered { key, pid, target } => {
            println!(
                "recovered key={key} pid={} target={target}",
                pid.map(|pid| pid.to_string())
                    .unwrap_or_else(|| "-".to_string())
            );
        }
    }
}

fn render_instance_list(list: &nvim_mcp::InstanceList) {
    if list.instances.is_empty() {
        println!("No Neovim instances found.");
        return;
    }
    for instance in &list.instances {
        println!(
            "pid={} source={} target={} project={}",
            instance
                .pid
                .map(|pid| pid.to_string())
                .unwrap_or_else(|| "-".to_string()),
            instance.source,
            instance.target,
            instance.project_root.as_deref().unwrap_or("-")
        );
        if !instance.aliases.is_empty() {
            println!("  aliases: {}", instance.aliases.join(", "));
        }
    }
}

async fn run_server(cli: Cli) -> Result<(), Box<dyn std::error::Error>> {
    let connect = cli.connect.unwrap_or(ConnectBehavior::Manual);
    let prompt_grant = cli.allow_prompt_auto_dismiss
        || std::env::var("NVIM_MCP_PROMPT_AUTO_DISMISS").as_deref() == Ok("1");
    for group in &cli.tool_group {
        if group != "diagnostics" {
            return Err(format!("unknown tool group '{group}'; supported: diagnostics").into());
        }
    }
    let mut server = NeovimMcpServer::with_connect_mode(Some(connect.to_string()))
        .with_prompt_recovery(prompt_grant)
        .with_tool_groups(cli.tool_group.clone());

    // Handle connection mode
    match connect {
        ConnectBehavior::Auto => {
            match auto_connect_current_project_targets(&server).await {
                Ok(connections) if connections.is_empty() => {
                    info!("No Neovim instances found for current project");
                }
                Ok(connections) => {
                    info!("Auto-connected to {} project instances", connections.len());
                }
                Err(failures) => {
                    warn!("Auto-connection failed for all {} targets", failures.len());
                    for (target, error) in &failures {
                        warn!("  {target}: {error}");
                    }
                    // Continue serving - manual connections still possible
                }
            }
        }
        ConnectBehavior::SpecificTarget(target) => {
            if let Err(e) = auto_connect_single_target(&server, &target).await {
                return Err(format!("Failed to connect to {}: {}", target, e).into());
            }
            info!("Connected to specific target {target}");
        }
        ConnectBehavior::Manual => {
            info!("Manual connection mode - use get_targets and connect tools");
        }
    }

    // Custom Lua tools are discovered only on an explicit `connect` /
    // `connect_tcp` call (see setup_new_client), never during startup
    // auto-connect, so a mere scan never loads plugins or registers tools.

    if let Some(port) = cli.http_port {
        // HTTP server mode
        let http_host = cli.http_host.unwrap_or_else(|| "127.0.0.1".to_string());
        let addr = format!("{}:{}", http_host, port);
        info!("Starting HTTP server on {}", addr);

        // Configure session manager with appropriate settings for multi-client scenarios:
        // - Increased channel capacity to handle concurrent requests from multiple clients
        // - No keep-alive timeout to prevent premature session closure
        let session_config = SessionConfig {
            channel_capacity: 64, // Increased from default 16 for multi-client support
            keep_alive: None,     // No timeout - sessions stay alive until explicitly closed
        };
        let session_manager = LocalSessionManager {
            sessions: tokio::sync::RwLock::new(std::collections::HashMap::new()),
            session_config,
        };

        // Keep the startup targets as descriptors only: each HTTP session
        // reconnects and re-verifies them on first use, and the template itself
        // holds no long-lived connections.
        server.capture_startup_targets_and_disconnect().await;

        let service = TowerToHyperService::new(StreamableHttpService::new(
            move || Ok(server.server_for_http_session()),
            session_manager.into(),
            StreamableHttpServerConfig {
                stateful_mode: true,
                ..Default::default()
            },
        ));
        let listener = tokio::net::TcpListener::bind(addr).await?;
        loop {
            let (io, peer_addr) = tokio::select! {
                _ = tokio::signal::ctrl_c() => break,
                accept = listener.accept() => {
                    let (stream, peer_addr) = accept?;
                    info!("Accepted connection from {}", peer_addr);
                    (TokioIo::new(stream), peer_addr)
                }
            };
            let service = service.clone();
            tokio::spawn(async move {
                let request_logging_service = service_fn(move |request: Request<Incoming>| {
                    let service = service.clone();
                    let peer_addr = peer_addr;
                    let method = request.method().clone();
                    let uri = request.uri().clone();
                    let context_id = format!("http:{}:{}:{}", peer_addr, method, uri.path());

                    info!(context_id = %context_id, "HTTP request: {} {} from {}", method, uri, peer_addr);

                    async move {
                        let response =
                            http_transport::handle_request(service.clone(), request).await;
                        match &response {
                            Ok(response) => {
                                info!(context_id = %context_id, "HTTP response: {}", response.status())
                            }
                            Err(error) => warn!(context_id = %context_id, "HTTP error: {}", error),
                        }
                        response
                    }
                });

                if let Err(e) = Builder::new(TokioExecutor::default())
                    .serve_connection(io, request_logging_service)
                    .await
                {
                    error!("HTTP connection error: {}", e);
                }
            });
        }
    } else {
        // Default stdio mode
        info!("Starting Neovim server on stdio");
        let debug_session = std::sync::Arc::clone(&server.debug_session);
        let service = server.serve(stdio()).await.inspect_err(|e| {
            error!("Error starting Neovim server: {}", e);
        })?;

        info!("Neovim server started, waiting for connections...");
        let waiting = service.waiting().await;
        // A normal transport EOF must run the same explicit shutdown path as
        // destroy so sandbox children, directories and ownership records are
        // released before the process exits.
        let _ = debug_session.shutdown().await;
        waiting?;
    };

    Ok(())
}

#[cfg(test)]
mod tests {
    use clap::Parser;

    use super::{Cli, Commands, ConnectBehavior, SkillsCommand};

    fn parse(args: &[&str]) -> Cli {
        let mut full = vec!["nvim-mcp"];
        full.extend_from_slice(args);
        Cli::try_parse_from(full).expect("parse arguments")
    }

    #[test]
    fn server_defaults_are_unchanged() {
        let cli = parse(&[]);
        assert!(cli.command.is_none());
        assert!(cli.connect.is_none());
        assert!(cli.http_port.is_none());
        assert!(cli.http_host.is_none());
        assert!(cli.log_file.is_none());
        assert!(cli.log_level.is_none());
        assert_eq!(cli.effective_log_level(), "debug");
    }

    #[test]
    fn explicit_service_options_are_parsed() {
        let cli = parse(&[
            "--connect",
            "auto",
            "--http-port",
            "8080",
            "--http-host",
            "0.0.0.0",
            "--log-level",
            "warn",
        ]);
        assert!(matches!(cli.connect, Some(ConnectBehavior::Auto)));
        assert_eq!(cli.http_port, Some(8080));
        assert_eq!(cli.http_host.as_deref(), Some("0.0.0.0"));
        assert_eq!(cli.effective_log_level(), "warn");
    }

    #[test]
    fn management_subcommands_parse_on_their_own() {
        let cli = parse(&["skills", "list"]);
        match cli.command {
            Some(Commands::Skills {
                command: SkillsCommand::List,
            }) => {}
            _ => panic!("unexpected command"),
        }
        assert!(cli.connect.is_none());

        let cli = parse(&["setup"]);
        assert!(matches!(cli.command, Some(Commands::Setup)));
    }

    #[test]
    fn management_parsing_records_an_explicit_log_level() {
        let cli = parse(&["--log-level", "warn", "skills", "list"]);
        assert_eq!(cli.log_level.as_deref(), Some("warn"));
        assert!(matches!(cli.command, Some(Commands::Skills { .. })));
    }
}
