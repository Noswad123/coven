use clap::builder::TypedValueParser;
use clap::{ArgGroup, CommandFactory, FromArgMatches, Parser, Subcommand};
use coven::{
    Result, actions, archive, checkpoint_decisions, checkpoint_guidance, checkpoint_workspace,
    collection, console, djinn_observation, execution, group_commands, init, lead, refresh,
    repositories, runtime, state_commands,
    storage::Delivery,
    task_mutation::{self, TaskOutput},
    tasks, workers, workspace_commands, workspace_commands as workspace,
};
use std::io::Write;
use std::path::PathBuf;
mod cli_operands;
#[cfg(test)]
#[path = "coordination/cli_tests.rs"]
mod coordination_cli_tests;

#[derive(Parser)]
#[command(name = "coven", version, about = "Manage multi-agent coven workspaces")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Plan or explicitly provision an implementation/review attempt with Ygg.
    Attempt {
        #[command(subcommand)]
        command: CheckoutAttemptCommand,
    },
    /// Preview or execute one foreground agent job; defaults to Djinn on PATH.
    Job {
        #[command(subcommand)]
        command: Job,
    },
    /// Fixture-backed coordination records; never dispatches native work.
    Coordination {
        #[command(subcommand)]
        command: Coordination,
    },
    /// Serve a private, read-only fleet observer and its Coven Web browser client.
    Observer {
        #[command(subcommand)]
        command: Observer,
    },
    /// Inspect this native executable's compatibility metadata without probing a runtime.
    Doctor {
        #[command(subcommand)]
        command: Doctor,
    },
    /// Preview or explicitly enable normal agent reporting in Kitsune.
    Integration {
        #[command(subcommand)]
        command: Integration,
    },
    /// Inspect existing targets or explicitly submit interactive input.
    Session {
        #[command(subcommand)]
        command: Session,
    },
    /// Explicit participant declarations and annotation-only publication.
    Group {
        #[command(subcommand)]
        command: Group,
    },
    /// Print a Scrum-style coven standup summary.
    Standup {
        #[arg(default_value = ".", allow_negative_numbers = true, value_parser=clap::builder::OsStringValueParser::new().map(PathBuf::from))]
        workspace: PathBuf,
    },
    /// Open the interactive agent console.
    Console {
        #[arg(default_value = ".", allow_negative_numbers = true, value_parser=clap::builder::OsStringValueParser::new().map(PathBuf::from))]
        workspace: PathBuf,
    },
    /// Set, show, or clear the coven lead.
    #[command(infer_long_args = true)]
    Lead {
        #[arg(num_args = 0.., allow_negative_numbers = true, value_parser=clap::builder::OsStringValueParser::new().map(PathBuf::from))]
        items: Vec<PathBuf>,
        #[arg(long, action = clap::ArgAction::Append, num_args = 0, default_missing_value = "true")]
        clear: Vec<bool>,
        #[arg(long, action = clap::ArgAction::Append, allow_negative_numbers = true)]
        message: Vec<String>,
    },
    /// Paste starter prompts into running agent panes.
    Bootstrap {
        #[arg(default_value = ".", allow_negative_numbers = true, value_parser=clap::builder::OsStringValueParser::new().map(PathBuf::from))]
        workspace: PathBuf,
    },
    /// Print the configured runtime launch plan.
    Plan {
        #[arg(default_value = ".", allow_negative_numbers = true, value_parser=clap::builder::OsStringValueParser::new().map(PathBuf::from))]
        workspace: PathBuf,
    },
    /// Start the workspace runtime, optionally replacing it first.
    #[command(alias = "start", infer_long_args = true, args_override_self = true)]
    Up {
        #[arg(default_value = ".", allow_negative_numbers = true, value_parser=clap::builder::OsStringValueParser::new().map(PathBuf::from))]
        workspace: PathBuf,
        #[arg(long)]
        replace: bool,
    },
    /// Restart the workspace runtime.
    Restart {
        #[arg(default_value = ".", allow_negative_numbers = true, value_parser=clap::builder::OsStringValueParser::new().map(PathBuf::from))]
        workspace: PathBuf,
    },
    /// Record a checkpoint approval and notify the selected agents.
    #[command(infer_long_args = true)]
    Approve {
        #[arg(num_args = 0.., allow_negative_numbers = true, value_parser=clap::builder::OsStringValueParser::new().map(PathBuf::from))]
        items: Vec<PathBuf>,
        #[arg(long, action = clap::ArgAction::Append, allow_negative_numbers = true)]
        agent: Vec<String>,
        #[arg(long, action = clap::ArgAction::Append, allow_negative_numbers = true)]
        message: Vec<String>,
        #[arg(long, action = clap::ArgAction::Append, allow_negative_numbers = true)]
        expect_revision: Vec<String>,
        #[arg(long, action = clap::ArgAction::Append, num_args = 0, default_missing_value = "true")]
        json: Vec<bool>,
    },
    /// Request checkpoint changes and notify the selected agents.
    #[command(infer_long_args = true)]
    Suggest {
        #[arg(required = true, num_args = 1.., allow_negative_numbers = true, value_parser=clap::builder::OsStringValueParser::new().map(PathBuf::from))]
        items: Vec<PathBuf>,
        #[arg(long, action = clap::ArgAction::Append, allow_negative_numbers = true)]
        agent: Vec<String>,
        #[arg(long, action = clap::ArgAction::Append, allow_negative_numbers = true)]
        expect_revision: Vec<String>,
        #[arg(long, action = clap::ArgAction::Append, num_args = 0, default_missing_value = "true")]
        json: Vec<bool>,
    },
    /// Interactively review checkpoint snapshots.
    #[command(infer_long_args = true)]
    Review {
        #[arg(num_args = 0.., allow_negative_numbers = true, value_parser=clap::builder::OsStringValueParser::new().map(PathBuf::from))]
        items: Vec<PathBuf>,
        #[arg(long, action = clap::ArgAction::Append, allow_negative_numbers = true)]
        agent: Vec<String>,
        #[arg(long, action = clap::ArgAction::Append, allow_negative_numbers = true)]
        message: Vec<String>,
    },
    /// Send literal text to an agent or all agents.
    Send {
        #[arg(required = true, num_args = 1.., allow_negative_numbers = true, value_parser=clap::builder::OsStringValueParser::new().map(PathBuf::from))]
        items: Vec<PathBuf>,
    },
    Agent {
        #[command(subcommand)]
        command: Agent,
    },
    /// Stop the workspace runtime without resetting launch consumption.
    #[command(alias = "stop")]
    Down {
        #[arg(default_value = ".", allow_negative_numbers = true, value_parser=clap::builder::OsStringValueParser::new().map(PathBuf::from))]
        workspace: PathBuf,
    },
    /// Inspect or pin repository facts; never authorizes Git writes or execution.
    Repository {
        #[command(subcommand)]
        command: Repository,
    },
    /// Inspect adapter compatibility without admitting worker execution.
    Worker {
        #[command(subcommand)]
        command: Worker,
    },
    /// Capture persisted evidence, not live activity or execution authority.
    Observe {
        #[command(subcommand)]
        command: Observe,
    },
    /// Suggest the next local checkpoint/status action; never approves or notifies.
    Next {
        #[arg(default_value = ".", allow_negative_numbers = true, value_parser=clap::builder::OsStringValueParser::new().map(PathBuf::from))]
        workspace: PathBuf,
    },
    /// Show or replace the local goal; empty text shows rather than clears.
    Goal {
        #[arg(num_args = 0.., allow_negative_numbers = true, value_parser=clap::builder::OsStringValueParser::new().map(PathBuf::from))]
        items: Vec<PathBuf>,
    },
    /// Append a local message and event; does not notify or invoke a runtime.
    Message {
        #[arg(required = true, num_args = 1.., allow_negative_numbers = true, value_parser=clap::builder::OsStringValueParser::new().map(PathBuf::from))]
        items: Vec<PathBuf>,
    },
    /// Print observed message history; literal text is not terminal-sanitized.
    #[command(infer_long_args = true, args_override_self = true)]
    Messages {
        #[arg(default_value = ".", allow_negative_numbers = true, value_parser=clap::builder::OsStringValueParser::new().map(PathBuf::from))]
        workspace: PathBuf,
        #[arg(long)]
        pretty: bool,
        #[arg(long)]
        raw: bool,
    },
    /// Print observed event history; literal text is not terminal-sanitized.
    #[command(infer_long_args = true, args_override_self = true)]
    Events {
        #[arg(default_value = ".", allow_negative_numbers = true, value_parser=clap::builder::OsStringValueParser::new().map(PathBuf::from))]
        workspace: PathBuf,
        #[arg(long)]
        pretty: bool,
        #[arg(long)]
        raw: bool,
    },
    /// Regenerate and print the local dashboard; this command writes dashboard.md.
    Status {
        #[arg(default_value = ".", allow_negative_numbers = true, value_parser=clap::builder::OsStringValueParser::new().map(PathBuf::from))]
        workspace: PathBuf,
    },
    /// Initialize a new snapshot workspace; never overwrite or start a runtime.
    #[command(infer_long_args = true, args_override_self = true)]
    Init {
        #[arg(default_value = ".", allow_negative_numbers = true, value_parser=clap::builder::OsStringValueParser::new().map(PathBuf::from))]
        workspace: PathBuf,
        #[arg(long, allow_negative_numbers = true)]
        name: Option<String>,
        #[arg(
            long,
            default_value = "Clippy,Srikanth,Jamal,Kris,Eric",
            allow_negative_numbers = true
        )]
        agents: String,
        #[arg(long, default_value = "oc", allow_negative_numbers = true)]
        opencode_command: String,
        #[arg(long, default_value = "herdr", value_parser = ["herdr", "tmux"])]
        multiplexer: String,
        #[arg(
            long,
            default_value = "interactive-demo",
            allow_negative_numbers = true
        )]
        example: String,
        #[arg(long)]
        blank: bool,
        /// Compatibility no-op; never authorizes a reset or overwrite.
        #[arg(long)]
        force: bool,
    },
    /// Regenerate only generated files in an existing workspace; never starts a runtime.
    Refresh {
        #[arg(default_value = ".", allow_negative_numbers = true, value_parser=clap::builder::OsStringValueParser::new().map(PathBuf::from))]
        workspace: PathBuf,
    },
    Checkpoint {
        #[command(subcommand)]
        command: Checkpoint,
    },
    Action {
        #[command(subcommand)]
        command: Action,
    },
    Execution {
        #[command(subcommand)]
        command: Execution,
    },
    State {
        #[command(subcommand)]
        command: State,
    },
    Task {
        #[command(subcommand)]
        command: Task,
    },
    Handoff {
        #[command(subcommand)]
        command: Handoff,
    },
}

#[derive(Subcommand)]
enum Doctor {
    /// Report build capabilities and defaults; never asserts live readiness or changes state.
    Status {
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand)]
enum Agent {
    /// Inert native fact configuration snippets; no automatic adoption or writes.
    NativeHooks {
        #[command(subcommand)]
        command: NativeHooks,
    },
    /// Capture one unordered native hook fact, never current activity state.
    ReportFact {
        #[command(flatten)]
        endpoint: AgentReportEndpoint,
        #[arg(long, value_parser = ["codex", "copilot"])]
        provider: String,
        #[arg(long)]
        event: String,
        #[arg(long)]
        json: bool,
        /// Hook mode: empty stdout and exit zero even on reporting failure.
        #[arg(long, conflicts_with = "json")]
        best_effort: bool,
    },
    /// Read normal observations; opaque IDs never establish native hosting.
    Observations {
        #[command(flatten)]
        endpoint: AgentReportEndpoint,
        #[arg(long)]
        json: bool,
    },
    Attention {
        #[command(subcommand)]
        command: Attention,
    },
    /// Assert a temporary navigation target, not a proven native attachment.
    Associate {
        #[command(flatten)]
        options: NavigationOptions,
        #[arg(long)]
        kitsune_socket: String,
        #[arg(long)]
        terminal: String,
        #[arg(long)]
        apply: bool,
    },
    Dissociate {
        #[command(flatten)]
        options: NavigationOptions,
        #[arg(long)]
        apply: bool,
    },
    /// Checked terminal navigation only. Preview unless --execute is supplied.
    Focus {
        #[command(flatten)]
        options: NavigationOptions,
        #[arg(long)]
        execute: bool,
    },
    /// Attached, opt-in normal-invocation receiver and attributed generic view.
    Run {
        workspace: PathBuf,
        #[arg(long)]
        socket: String,
        #[arg(long)]
        kitsune_socket: String,
        #[arg(long)]
        source: String,
        #[arg(long)]
        json: bool,
    },
    /// Read a closed Djinn native event envelope from bounded stdin.
    ReportNative {
        #[command(flatten)]
        endpoint: AgentReportEndpoint,
        #[arg(long)]
        json: bool,
    },
    /// Read-only initial local full-TUI display target capture.
    AttachmentTarget {
        #[command(flatten)]
        endpoint: AgentReportEndpoint,
        #[arg(long)]
        json: bool,
    },
    /// Report one bounded producer-declared selected-root attachment frame.
    ReportAttachment {
        #[command(flatten)]
        endpoint: AgentReportEndpoint,
        #[arg(long)]
        json: bool,
    },
    /// Interpret generic reported foreground-process evidence; never authorizes input.
    Discover {
        #[command(flatten)]
        options: DiscoveryOptions,
    },
    /// Run Coven's foreground reference receiver; never starts a provider.
    Serve {
        #[arg(allow_negative_numbers = true, value_parser=clap::builder::OsStringValueParser::new().map(PathBuf::from))]
        workspace: PathBuf,
        #[arg(long, allow_negative_numbers = true)]
        socket: String,
        #[arg(long, default_value = "60", allow_hyphen_values = true)]
        duration: i64,
        #[arg(long, requires = "source", allow_negative_numbers = true)]
        kitsune_socket: Option<String>,
        #[arg(long, requires = "kitsune_socket", allow_negative_numbers = true)]
        source: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Read supported native hook JSON and report once to Coven, not Kitsune.
    Report {
        #[command(flatten)]
        endpoint: AgentReportEndpoint,
        #[arg(long, value_parser = ["claude", "codex", "copilot"])]
        provider: String,
        #[arg(long, value_parser = ["SessionStart", "UserPromptSubmit", "PreToolUse", "PostToolUse", "Stop", "SessionEnd", "SubagentStop"])]
        event: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Read a Coven extension envelope, not native hook JSON, and report once.
    ReportExtension {
        #[command(flatten)]
        endpoint: AgentReportEndpoint,
        #[arg(long, value_parser = ["pi", "opencode"])]
        provider: String,
        #[arg(long, value_parser = ["session_start", "session.created", "session.updated"])]
        event: String,
        #[arg(long)]
        json: bool,
    },
    /// Inspect captured unverified records from a selected Coven receiver.
    Inventory {
        #[arg(long, allow_negative_numbers = true)]
        socket: String,
        #[arg(long)]
        json: bool,
    },
    /// Explicit provider hook configuration; mutation requires --apply.
    Hooks {
        #[command(subcommand)]
        command: AgentHooks,
    },
    /// Explicit reference-extension placement; mutation requires --apply.
    Extensions {
        #[command(subcommand)]
        command: AgentExtensions,
    },
    /// Explicit native activity assets; independent of reference extensions.
    NativeExtensions {
        #[command(subcommand)]
        command: AgentExtensions,
    },
    Status {
        #[arg(num_args = 0.., allow_negative_numbers = true, value_parser=clap::builder::OsStringValueParser::new().map(PathBuf::from))]
        items: Vec<PathBuf>,
    },
    Start {
        #[arg(required = true, num_args = 1.., allow_negative_numbers = true, value_parser=clap::builder::OsStringValueParser::new().map(PathBuf::from))]
        items: Vec<PathBuf>,
    },
    Stop {
        #[arg(required = true, num_args = 1.., allow_negative_numbers = true, value_parser=clap::builder::OsStringValueParser::new().map(PathBuf::from))]
        items: Vec<PathBuf>,
    },
    Restart {
        #[arg(required = true, num_args = 1.., allow_negative_numbers = true, value_parser=clap::builder::OsStringValueParser::new().map(PathBuf::from))]
        items: Vec<PathBuf>,
    },
    Send {
        #[arg(required = true, num_args = 1.., allow_negative_numbers = true, value_parser=clap::builder::OsStringValueParser::new().map(PathBuf::from))]
        items: Vec<PathBuf>,
    },
}

#[derive(clap::Args)]
struct IntegrationOptions {
    /// Defaults to Kitsune's startup config selection, never a temporary directory.
    #[arg(long)]
    kitsune_config: Option<PathBuf>,
    /// Defaults to this Coven executable; no PATH or sibling-build discovery.
    #[arg(long)]
    executable: Option<PathBuf>,
    #[arg(long)]
    state_root: Option<PathBuf>,
    #[arg(long)]
    apply: bool,
    #[arg(long)]
    json: bool,
}

#[derive(Subcommand)]
enum Integration {
    /// Inspect generated startup settings without changing anything.
    Plan(IntegrationOptions),
    /// Enable normal reporting; remains a preview unless --apply is supplied.
    Enable(IntegrationOptions),
    /// Restore an unchanged managed configuration; requires --apply to write.
    Disable(IntegrationOptions),
    /// Attached helper invoked by the generated Kitsune startup configuration.
    #[command(hide = true)]
    Runtime {
        #[arg(long)]
        state_root: Option<PathBuf>,
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand)]
enum Attention {
    List {
        #[command(flatten)]
        endpoint: AgentReportEndpoint,
        #[arg(long)]
        json: bool,
    },
    Acknowledge {
        observation: String,
        #[command(flatten)]
        endpoint: AgentReportEndpoint,
        #[arg(long)]
        expected_epoch: String,
        #[arg(long)]
        expected_revision: String,
        #[arg(long)]
        apply: bool,
        #[arg(long)]
        json: bool,
    },
}

#[derive(clap::Args)]
struct NavigationOptions {
    observation: String,
    #[command(flatten)]
    endpoint: AgentReportEndpoint,
    #[arg(long)]
    expected_epoch: String,
    #[arg(long)]
    expected_revision: Option<String>,
    #[arg(long)]
    json: bool,
}

#[derive(clap::Args)]
struct AgentReportEndpoint {
    #[arg(
        long,
        allow_negative_numbers = true,
        required_unless_present = "from_kitsune",
        conflicts_with = "from_kitsune"
    )]
    socket: Option<String>,
    /// Use the active, private Coven instance selected by this Kitsune pane.
    #[arg(long)]
    from_kitsune: bool,
    #[arg(long, requires = "from_kitsune")]
    state_root: Option<PathBuf>,
}

impl AgentReportEndpoint {
    fn resolve(self) -> Result<String> {
        match (self.socket, self.from_kitsune) {
            (Some(socket), false) => Ok(socket),
            (None, true) => coven::integration_runtime::reporter_socket(self.state_root.as_deref()),
            _ => Err(coven::Error::invalid_cli_arguments()),
        }
    }
}

fn installer_endpoint(
    socket: Option<String>,
    from_kitsune: bool,
    state_root: Option<PathBuf>,
) -> Result<Option<String>> {
    match (socket, from_kitsune) {
        (None, true) => Ok(Some(coven::integration_route::installed_pin(
            state_root.as_deref(),
        )?)),
        (socket, false) if state_root.is_none() => Ok(socket),
        _ => Err(coven::Error::invalid_cli_arguments()),
    }
}

fn installer_executable(
    executable: Option<String>,
    from_kitsune: bool,
    installing: bool,
) -> Result<Option<String>> {
    if executable.is_none() && from_kitsune && installing {
        return Ok(Some(
            std::env::current_exe()?
                .into_os_string()
                .into_string()
                .map_err(|_| coven::Error::invalid_cli_arguments())?,
        ));
    }
    Ok(executable)
}

#[derive(clap::Args)]
struct ProviderHookOptions {
    #[arg(long, value_parser = ["claude", "codex", "copilot"])]
    provider: String,
    #[arg(long, allow_negative_numbers = true, value_parser=clap::builder::OsStringValueParser::new().map(PathBuf::from))]
    config_root: PathBuf,
    #[arg(long, allow_negative_numbers = true)]
    executable: Option<String>,
    #[arg(long, allow_negative_numbers = true, conflicts_with = "from_kitsune")]
    socket: Option<String>,
    #[arg(long)]
    from_kitsune: bool,
    #[arg(long, requires = "from_kitsune")]
    state_root: Option<PathBuf>,
    #[arg(long)]
    migrate_kitsune: bool,
    #[arg(long)]
    apply: bool,
    #[arg(long)]
    json: bool,
}

#[derive(clap::Args)]
struct DiscoveryOptions {
    #[arg(long, allow_negative_numbers = true)]
    socket: String,
    #[arg(long, allow_negative_numbers = true)]
    pane: Option<String>,
    #[arg(long, requires = "pane", allow_negative_numbers = true)]
    expected_terminal: Option<String>,
    #[arg(long, default_value = "3", allow_hyphen_values = true)]
    timeout: f64,
    #[arg(long, default_value = "1048576", allow_hyphen_values = true)]
    max_response_bytes: i64,
    #[arg(long)]
    watch: bool,
    #[arg(long, requires = "watch", allow_hyphen_values = true)]
    duration: Option<f64>,
    #[arg(long, requires = "watch", allow_hyphen_values = true)]
    interval: Option<f64>,
    #[arg(long, requires_all = ["watch", "source"])]
    present: bool,
    #[arg(long, requires = "present", allow_negative_numbers = true)]
    source: Option<String>,
    #[arg(long)]
    json: bool,
}

#[derive(Subcommand)]
enum AgentHooks {
    Plan(ProviderHookOptions),
    Install(ProviderHookOptions),
    Uninstall(ProviderHookOptions),
    Rollback(ProviderHookOptions),
}

#[derive(Subcommand)]
enum NativeHooks {
    /// Generate a snippet for explicit manual handoff, not an installation preview.
    Plan {
        #[arg(long, value_parser = ["codex", "copilot"])]
        provider: String,
        #[arg(long, allow_negative_numbers = true)]
        executable: String,
        #[arg(long, allow_negative_numbers = true)]
        config_root: PathBuf,
        #[command(flatten)]
        endpoint: AgentReportEndpoint,
        #[arg(long)]
        json: bool,
    },
}

#[derive(clap::Args)]
struct ExtensionOptions {
    #[arg(long, value_parser = ["pi", "opencode"])]
    provider: String,
    #[arg(long, allow_negative_numbers = true, value_parser=clap::builder::OsStringValueParser::new().map(PathBuf::from))]
    extension_root: PathBuf,
    #[arg(long, allow_negative_numbers = true)]
    executable: Option<String>,
    #[arg(long, allow_negative_numbers = true, conflicts_with = "from_kitsune")]
    socket: Option<String>,
    #[arg(long)]
    from_kitsune: bool,
    #[arg(long, requires = "from_kitsune")]
    state_root: Option<PathBuf>,
    #[arg(long)]
    migrate_kitsune: bool,
    #[arg(long)]
    apply: bool,
    #[arg(long)]
    json: bool,
}

#[derive(Subcommand)]
enum AgentExtensions {
    Plan(ExtensionOptions),
    Install(ExtensionOptions),
    Uninstall(ExtensionOptions),
    Rollback(ExtensionOptions),
}

#[derive(clap::Args)]
struct SessionOutput {
    #[arg(long, default_value = "3", allow_hyphen_values = true)]
    timeout: f64,
    #[arg(long)]
    json: bool,
}

#[derive(clap::Args)]
struct SessionInspection {
    #[arg(allow_negative_numbers = true, value_parser=clap::builder::OsStringValueParser::new().map(PathBuf::from))]
    workspace: PathBuf,
    #[arg(long, allow_negative_numbers = true)]
    socket: String,
    #[arg(long, default_value = "djinn", value_parser = ["djinn"])]
    runtime: String,
    #[arg(long, allow_negative_numbers = true)]
    group: Option<String>,
    #[arg(long, allow_negative_numbers = true)]
    member: Option<String>,
    #[arg(long)]
    recognized_only: bool,
    #[arg(long, default_value = "3", allow_hyphen_values = true)]
    timeout: f64,
    #[arg(long, default_value = "1048576", allow_hyphen_values = true)]
    max_response_bytes: i64,
    #[arg(long)]
    json: bool,
}

impl SessionInspection {
    fn request(
        &self,
        pane: Option<String>,
        expected_terminal: Option<String>,
    ) -> Result<coven::session_inspection::Request> {
        Ok(coven::session_inspection::Request {
            workspace: self.workspace.clone(),
            socket: self.socket.clone(),
            pane,
            expected_terminal,
            runtime: self.runtime.clone(),
            timeout: self.timeout,
            max_response_bytes: self
                .max_response_bytes
                .try_into()
                .map_err(|_| coven::Error::invalid_cli_arguments())?,
            group: self.group.clone(),
            member: self.member.clone(),
            recognized_only: self.recognized_only,
        })
    }
}

#[derive(clap::Args)]
struct SessionInteractive {
    #[arg(allow_negative_numbers = true, value_parser=clap::builder::OsStringValueParser::new().map(PathBuf::from))]
    workspace: PathBuf,
    #[arg(long, value_parser = ["djinn", "claude", "codex", "copilot", "devin", "droid", "kimi", "mastracode", "pi", "omp", "hermes", "opencode", "qodercli", "kilo", "cursor", "grok"])]
    runtime: String,
    #[arg(long, value_enum)]
    session_kind: Option<ResumeReferenceKind>,
    #[arg(long, allow_negative_numbers = true)]
    executable: String,
    #[arg(long, allow_negative_numbers = true)]
    socket: String,
    #[arg(long, allow_negative_numbers = true)]
    pane: String,
    #[arg(long, allow_negative_numbers = true)]
    expected_terminal: String,
    #[arg(long)]
    execute: bool,
    #[command(flatten)]
    output: SessionOutput,
}

impl SessionInteractive {
    fn request(
        &self,
        operation: coven::interactive_sessions::Operation,
        session: Option<String>,
    ) -> coven::interactive_sessions::Request {
        coven::interactive_sessions::Request {
            workspace: self.workspace.clone(),
            operation,
            runtime: self.runtime.clone(),
            executable: self.executable.clone(),
            socket: self.socket.clone(),
            pane: self.pane.clone(),
            expected_terminal: self.expected_terminal.clone(),
            session,
            session_kind: self.session_kind.map(|kind| match kind {
                ResumeReferenceKind::Id => coven::interactive_sessions::SessionKind::Id,
                ResumeReferenceKind::Path => coven::interactive_sessions::SessionKind::Path,
            }),
            timeout: self.output.timeout,
            execute: self.execute,
        }
    }
}

#[derive(Subcommand)]
enum CheckoutAttemptCommand {
    /// Emit the complete Ygg-backed plan as JSON; no checkout or job is created.
    Plan {
        source: PathBuf,
        #[arg(long = "base", value_name = "FULL_COMMIT", value_parser = attempt_base_commit)]
        base_commit: String,
        #[arg(long, value_name = "NEW_BRANCH")]
        branch: String,
        #[arg(long = "path", value_name = "ABSENT_ABSOLUTE", value_parser = attempt_absolute_path)]
        target: PathBuf,
        #[arg(long, default_value_t = 600, value_parser = clap::value_parser!(u64).range(1..=3600))]
        timeout_seconds: u64,
    },
    /// Explicitly apply a saved plan, then run implementation/review. Normal Ygg attachments apply at apply time.
    #[command(group(ArgGroup::new("attempt_task_input").args(["prompt_file", "prompt"]).required(true).multiple(false)))]
    Run {
        #[arg(long)]
        plan_file: PathBuf,
        /// Required even for dry-run; dry-run still performs no allocation/apply/provider dispatch.
        #[arg(long, required = true)]
        apply_checkout: bool,
        /// Existing task file; relative paths use the invocation cwd.
        #[arg(long)]
        prompt_file: Option<PathBuf>,
        /// Literal task, visible in argv/shell history; use --prompt-file to avoid that exposure.
        #[arg(long, allow_hyphen_values = false)]
        prompt: Option<String>,
        #[arg(long = "from", value_name = "JOB_ID")]
        from_job: Option<String>,
        #[arg(long, value_enum, default_value = "djinn")]
        agent: coven::jobs::Agent,
        #[arg(long, default_value_t = 600, value_parser = clap::value_parser!(u64).range(1..=3600))]
        timeout_seconds: u64,
        #[arg(long, default_value_t = 4 * 1024 * 1024, value_parser = clap::value_parser!(u64).range(1024..=16 * 1024 * 1024).map(|value| value as usize))]
        max_output_bytes: usize,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        json: bool,
    },
    /// Inspect retained attempt data only; never provisions or resumes work.
    Show {
        attempt_id: String,
        #[arg(long)]
        json: bool,
    },
    /// Probe the actual attempt owner separately from retained state.
    Status {
        attempt_id: String,
        #[arg(long)]
        json: bool,
    },
    /// Request owner cancellation; checkout creation/removal is not implied.
    Cancel {
        attempt_id: String,
        #[arg(long)]
        json: bool,
    },
    /// Open the attempt retention directory in nvim, not the provisioned checkout.
    Open { attempt_id: String },
}

fn attempt_base_commit(value: &str) -> std::result::Result<String, &'static str> {
    if matches!(value.len(), 40 | 64) && value.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        Ok(value.to_owned())
    } else {
        Err(
            "--base requires a full 40- or 64-digit hexadecimal commit ID, not a symbolic reference",
        )
    }
}

fn attempt_absolute_path(value: &str) -> std::result::Result<PathBuf, &'static str> {
    let path = PathBuf::from(value);
    if path.is_absolute() {
        Ok(path)
    } else {
        Err("--path requires an absent absolute target path; absence is checked by planning")
    }
}

#[derive(Clone, Copy, clap::ValueEnum)]
enum ResumeReferenceKind {
    Id,
    Path,
}

#[derive(Subcommand)]
enum Session {
    /// Inspect or explicitly execute workspace-scoped recovery selections.
    Recovery {
        #[command(subcommand)]
        command: SessionRecovery,
    },
    #[command(infer_long_args = true, args_override_self = true)]
    List {
        #[command(flatten)]
        options: SessionInspection,
    },
    #[command(infer_long_args = true, args_override_self = true)]
    Inspect {
        #[command(flatten)]
        options: SessionInspection,
        #[arg(long, allow_negative_numbers = true)]
        pane: String,
        #[arg(long, allow_negative_numbers = true)]
        expected_terminal: Option<String>,
    },
    #[command(infer_long_args = true, args_override_self = true)]
    Watch {
        #[command(flatten)]
        options: SessionInspection,
        #[arg(long, allow_negative_numbers = true)]
        pane: Option<String>,
        #[arg(long, allow_negative_numbers = true)]
        expected_terminal: Option<String>,
        #[arg(long, default_value = "60", allow_hyphen_values = true)]
        duration: f64,
        #[arg(long, default_value = "2", allow_hyphen_values = true)]
        interval: f64,
    },
    #[command(infer_long_args = true, args_override_self = true)]
    Start {
        #[command(flatten)]
        options: SessionInteractive,
    },
    #[command(infer_long_args = true, args_override_self = true)]
    Resume {
        #[command(flatten)]
        options: SessionInteractive,
        #[arg(long, allow_negative_numbers = true)]
        session: String,
    },
    /// Inspect literal provider resume argv; never launches or submits input.
    PlanResume {
        #[arg(long, allow_negative_numbers = true)]
        runtime: String,
        #[arg(long, allow_negative_numbers = true)]
        source: String,
        #[arg(long, value_enum)]
        session_kind: ResumeReferenceKind,
        #[arg(long, allow_negative_numbers = true)]
        session: String,
        /// Unchecked absolute override for argv[0]; no executable lookup.
        #[arg(long, allow_negative_numbers = true)]
        executable: Option<String>,
        #[arg(long)]
        json: bool,
    },
    #[command(infer_long_args = true, args_override_self = true)]
    PromptCapabilities {
        #[arg(long, allow_negative_numbers = true)]
        native_socket: String,
        #[command(flatten)]
        output: SessionOutput,
    },
    #[command(infer_long_args = true, args_override_self = true)]
    Prompt {
        #[arg(allow_negative_numbers = true, value_parser=clap::builder::OsStringValueParser::new().map(PathBuf::from))]
        workspace: PathBuf,
        #[arg(long, allow_negative_numbers = true)]
        native_socket: String,
        #[arg(long, allow_negative_numbers = true)]
        expected_runtime: String,
        #[arg(long, allow_negative_numbers = true)]
        session: String,
        #[arg(long, allow_negative_numbers = true)]
        request_id: String,
        #[arg(long, allow_negative_numbers = true)]
        prompt_file: String,
        #[arg(long)]
        execute: bool,
        #[command(flatten)]
        output: SessionOutput,
    },
}

#[derive(Subcommand)]
enum SessionRecovery {
    Inspect {
        #[arg(allow_negative_numbers = true, value_parser=clap::builder::OsStringValueParser::new().map(PathBuf::from))]
        workspace: PathBuf,
        #[arg(long)]
        json: bool,
    },
    Run {
        #[arg(allow_negative_numbers = true, value_parser=clap::builder::OsStringValueParser::new().map(PathBuf::from))]
        workspace: PathBuf,
        #[arg(long, allow_negative_numbers = true, value_parser=clap::builder::OsStringValueParser::new().map(PathBuf::from))]
        file: PathBuf,
        #[arg(long, allow_negative_numbers = true)]
        socket: String,
        #[arg(long, allow_negative_numbers = true)]
        expect_recovery_revision: String,
        #[arg(long)]
        execute: bool,
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand)]
enum Repository {
    /// Read frozen registration; optional verification only observes current Git facts.
    #[command(infer_long_args = true, args_override_self = true)]
    Inspect {
        #[arg(default_value = ".", allow_negative_numbers = true, value_parser=clap::builder::OsStringValueParser::new().map(PathBuf::from))]
        workspace: PathBuf,
        #[arg(long)]
        verify: bool,
        /// Emit JSON instead of the human report; the CLI adds one terminal LF.
        #[arg(long)]
        json: bool,
    },
    /// Pin an existing checkout and full commit; no Git mutation or execution permission.
    #[command(infer_long_args = true, args_override_self = true)]
    Register {
        #[arg(default_value = ".", allow_negative_numbers = true, value_parser=clap::builder::OsStringValueParser::new().map(PathBuf::from))]
        workspace: PathBuf,
        #[arg(long, allow_negative_numbers = true, value_parser=clap::builder::OsStringValueParser::new().map(PathBuf::from))]
        path: PathBuf,
        #[arg(long, allow_negative_numbers = true)]
        base: String,
        #[arg(long, allow_negative_numbers = true)]
        delivery_target: String,
        #[arg(long, allow_negative_numbers = true)]
        expect_repository_revision: String,
        /// Emit JSON instead of the human report; the CLI adds one terminal LF.
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand)]
enum Worker {
    /// Help-only fail-closed inspection; never grants admission or execution permission.
    #[command(infer_long_args = true, args_override_self = true)]
    Readiness {
        #[arg(default_value = ".", allow_negative_numbers = true, value_parser=clap::builder::OsStringValueParser::new().map(PathBuf::from))]
        workspace: PathBuf,
        #[arg(long, default_value = "djinn", value_parser = ["djinn"])]
        adapter: String,
        #[arg(long, default_value = "research-readonly", value_parser = ["research-readonly"])]
        profile: String,
        #[arg(long, allow_negative_numbers = true, value_parser=clap::builder::OsStringValueParser::new().map(PathBuf::from))]
        executable: Option<PathBuf>,
        #[arg(long, default_value = "3", allow_hyphen_values = true)]
        timeout: f64,
        #[arg(long, default_value = "131072", allow_hyphen_values = true)]
        max_output_bytes: i64,
        /// Emit JSON instead of the human report; the CLI adds one terminal LF.
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand)]
enum Observe {
    /// Observe an explicitly selected Kitsune API endpoint.
    #[command(infer_long_args = true, args_override_self = true)]
    Kitsune {
        #[arg(long, allow_negative_numbers = true)]
        socket: String,
        #[arg(long, allow_negative_numbers = true)]
        process_pane: Option<String>,
        /// Compare reported built-in agent hints with generic Djinn-family evidence.
        #[arg(long, conflicts_with = "process_pane")]
        compare_agents: bool,
        #[arg(long, default_value = "3", allow_hyphen_values = true)]
        timeout: f64,
        #[arg(long, default_value = "1048576", allow_hyphen_values = true)]
        max_response_bytes: i64,
        #[arg(long)]
        json: bool,
    },
    /// Read one explicitly pinned live artifact.
    #[command(infer_long_args = true, args_override_self = true)]
    DjinnLive {
        #[command(flatten)]
        source: LiveSource,
        #[arg(long)]
        json: bool,
    },
    /// Read persisted folder evidence from an explicit trusted producer, never agent work.
    #[command(infer_long_args = true, args_override_self = true)]
    Djinn {
        /// Explicit UTF-8 executable selector, validated by the observation service.
        #[arg(long, allow_negative_numbers = true)]
        executable: String,
        /// Explicit UTF-8 folder selector, not a UI/native session ID.
        #[arg(long, allow_negative_numbers = true)]
        folder: String,
        #[arg(long, default_value = "3", allow_hyphen_values = true)]
        timeout: f64,
        #[arg(long, default_value = "131072", allow_hyphen_values = true)]
        max_output_bytes: i64,
        /// Emit compact ASCII JSON rather than pretty JSON; CLI adds one terminal LF.
        #[arg(long)]
        json: bool,
    },
}

#[derive(clap::Args)]
struct GroupTarget {
    #[arg(allow_negative_numbers = true, value_parser=clap::builder::OsStringValueParser::new().map(PathBuf::from))]
    workspace: PathBuf,
    #[arg(allow_negative_numbers = true)]
    group: String,
}

#[derive(clap::Args)]
struct GroupMember {
    #[command(flatten)]
    target: GroupTarget,
    #[arg(long, allow_negative_numbers = true)]
    member: String,
    #[arg(long, allow_negative_numbers = true)]
    expect_revision: Option<String>,
    #[arg(long)]
    json: bool,
}

#[derive(clap::Args)]
struct LiveSource {
    #[arg(long, allow_negative_numbers = true)]
    file: String,
    #[arg(long, allow_negative_numbers = true)]
    runtime: String,
    #[arg(long, allow_negative_numbers = true)]
    instance: String,
    #[arg(long, allow_negative_numbers = true)]
    session: String,
    #[arg(long, default_value = "1", allow_hyphen_values = true)]
    timeout: f64,
}

#[derive(Subcommand)]
enum Group {
    /// Present Coven-owned rows and consume read-only selection intents.
    #[command(infer_long_args = true, args_override_self = true)]
    Present {
        #[command(flatten)]
        target: GroupTarget,
        #[arg(long, allow_negative_numbers = true)]
        socket: String,
        #[arg(long, allow_negative_numbers = true)]
        source: String,
        #[arg(long, default_value = "60", allow_hyphen_values = true)]
        duration: i64,
        #[arg(long)]
        json: bool,
    },
    #[command(infer_long_args = true, args_override_self = true)]
    Create {
        #[command(flatten)]
        target: GroupTarget,
        #[arg(long, allow_negative_numbers = true)]
        name: Option<String>,
        #[arg(long, allow_negative_numbers = true)]
        expect_revision: Option<String>,
        #[arg(long)]
        json: bool,
    },
    #[command(infer_long_args = true, args_override_self = true)]
    Add {
        #[command(flatten)]
        member: GroupMember,
        #[arg(long, allow_negative_numbers = true)]
        role: String,
        #[arg(long, allow_negative_numbers = true)]
        socket: String,
        #[arg(long, allow_negative_numbers = true)]
        pane: String,
        #[arg(long)]
        process_evidence: bool,
        #[arg(long)]
        rebind: bool,
    },
    #[command(infer_long_args = true, args_override_self = true)]
    Remove {
        #[command(flatten)]
        member: GroupMember,
    },
    #[command(infer_long_args = true, args_override_self = true)]
    List {
        #[arg(allow_negative_numbers = true, value_parser=clap::builder::OsStringValueParser::new().map(PathBuf::from))]
        workspace: PathBuf,
        #[arg(long)]
        json: bool,
    },
    #[command(infer_long_args = true, args_override_self = true)]
    AttachLive {
        #[command(flatten)]
        member: GroupMember,
        #[command(flatten)]
        source: LiveSource,
        #[arg(long)]
        reattach: bool,
    },
    #[command(infer_long_args = true, args_override_self = true)]
    DetachLive {
        #[command(flatten)]
        member: GroupMember,
    },
    #[command(infer_long_args = true, args_override_self = true)]
    Status {
        #[command(flatten)]
        target: GroupTarget,
        #[arg(long, allow_negative_numbers = true)]
        member: Option<String>,
        #[arg(long, default_value = "1", allow_hyphen_values = true)]
        timeout: f64,
        #[arg(long)]
        json: bool,
    },
    #[command(infer_long_args = true, args_override_self = true)]
    Publish {
        #[command(flatten)]
        target: GroupTarget,
        #[arg(long, allow_negative_numbers = true)]
        socket: String,
        #[arg(long, allow_negative_numbers = true)]
        source: String,
        #[arg(long, default_value = "60", allow_hyphen_values = true)]
        duration: i64,
        #[arg(long)]
        live: bool,
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand)]
enum Checkpoint {
    /// Inspect a checkpoint after ordered workspace validation; no approvals or writes.
    #[command(infer_long_args = true)]
    Inspect {
        #[arg(value_name = "WORKSPACE_OR_CHECKPOINT", num_args = 0.., allow_negative_numbers = true, value_parser=clap::builder::OsStringValueParser::new().map(PathBuf::from))]
        items: Vec<PathBuf>,
        #[arg(long, action = clap::ArgAction::Append, num_args = 0, default_missing_value = "true")]
        json: Vec<bool>,
    },
}

#[derive(Subcommand)]
enum Action {
    #[command(infer_long_args = true, args_override_self = true)]
    EnableRuntimeLaunch {
        #[arg(default_value = ".", allow_negative_numbers = true, value_parser=clap::builder::OsStringValueParser::new().map(PathBuf::from))]
        workspace: PathBuf,
        #[arg(long)]
        json: bool,
    },
    #[command(infer_long_args = true, args_override_self = true)]
    PrepareRuntimeLaunch {
        #[arg(default_value = ".", allow_negative_numbers = true, value_parser=clap::builder::OsStringValueParser::new().map(PathBuf::from))]
        workspace: PathBuf,
        #[arg(long)]
        json: bool,
    },
    #[command(infer_long_args = true, args_override_self = true)]
    Submit {
        #[command(flatten)]
        selector: ActionSelector,
        #[arg(long, allow_negative_numbers = true)]
        expect_manifest: String,
        #[arg(long, allow_negative_numbers = true)]
        expect_checkpoint: String,
        #[arg(long, allow_negative_numbers = true)]
        expect_decision: String,
        #[arg(long)]
        json: bool,
    },
    #[command(infer_long_args = true, args_override_self = true)]
    AcknowledgeUnknown {
        #[command(flatten)]
        selector: ActionSelector,
        #[arg(long, allow_negative_numbers = true)]
        expect_claim: String,
        #[arg(long)]
        json: bool,
    },
    #[command(infer_long_args = true, args_override_self = true)]
    Stop {
        #[command(flatten)]
        selector: ActionSelector,
        #[arg(long)]
        json: bool,
    },
    /// Inspect captured launch authority and its checkpoint without runtime effects.
    #[command(infer_long_args = true, args_override_self = true)]
    Inspect {
        #[arg(value_name = "WORKSPACE_OR_ACTION_ID", allow_negative_numbers = true, value_parser=clap::builder::OsStringValueParser::new().map(PathBuf::from))]
        workspace_or_action: PathBuf,
        #[arg(value_name = "ACTION_ID", allow_negative_numbers = true)]
        action_id: Option<String>,
        #[arg(long)]
        json: bool,
    },
}

#[derive(clap::Args)]
struct ActionSelector {
    #[arg(value_name = "WORKSPACE_OR_ACTION_ID", allow_negative_numbers = true, value_parser=clap::builder::OsStringValueParser::new().map(PathBuf::from))]
    workspace_or_action: PathBuf,
    #[arg(value_name = "ACTION_ID", allow_negative_numbers = true)]
    action_id: Option<String>,
}

#[derive(Subcommand)]
enum Execution {
    /// Enable local preparation authority; never dispatches work or starts a runtime.
    #[command(infer_long_args = true)]
    Enable {
        #[arg(default_value = ".", allow_negative_numbers = true, value_parser=clap::builder::OsStringValueParser::new().map(PathBuf::from))]
        workspace: PathBuf,
        #[command(flatten)]
        options: ExecutionWriteFlags,
    },
    /// Enroll a task's source for preparation; never dispatches work.
    #[command(infer_long_args = true)]
    Enroll {
        #[arg(value_name = "WORKSPACE_OR_TASK_ID", required = true, num_args = 1..=2, allow_negative_numbers = true, value_parser=clap::builder::OsStringValueParser::new().map(PathBuf::from))]
        items: Vec<PathBuf>,
        #[arg(long, required = true, action = clap::ArgAction::Append, allow_negative_numbers = true)]
        expect_tasks_revision: Vec<String>,
        #[arg(long, action = clap::ArgAction::Append, num_args = 0, default_missing_value = "true")]
        rebind_source: Vec<bool>,
        #[command(flatten)]
        options: ExecutionWriteFlags,
    },
    /// Upgrade local preparation authority; never dispatches work or starts a runtime.
    #[command(infer_long_args = true)]
    Upgrade {
        #[arg(default_value = ".", allow_negative_numbers = true, value_parser=clap::builder::OsStringValueParser::new().map(PathBuf::from))]
        workspace: PathBuf,
        #[command(flatten)]
        options: ExecutionWriteFlags,
    },
    /// Explicitly confirm authority or preserve a pending activation; no source/runtime access.
    #[command(infer_long_args = true, args_override_self = true,
        group(ArgGroup::new("execution_recovery_mode").required(true).multiple(false)
            .args(["confirm_authority", "archive_pending"])))]
    Recover {
        #[arg(default_value = ".", allow_negative_numbers = true, value_parser=clap::builder::OsStringValueParser::new().map(PathBuf::from))]
        workspace: PathBuf,
        #[arg(long)]
        confirm_authority: bool,
        #[arg(long)]
        archive_pending: bool,
        #[arg(long, action = clap::ArgAction::Append, allow_negative_numbers = true)]
        expect_execution_revision: Vec<String>,
        #[arg(long, action = clap::ArgAction::Append, num_args = 0, default_missing_value = "true")]
        json: Vec<bool>,
    },
    /// Inspect retained preparation and assess current source under an existing lock.
    #[command(infer_long_args = true)]
    Inspect {
        #[arg(default_value = ".", allow_negative_numbers = true, value_parser=clap::builder::OsStringValueParser::new().map(PathBuf::from))]
        workspace: PathBuf,
        #[arg(long, action = clap::ArgAction::Append, num_args = 0, default_missing_value = "true")]
        json: Vec<bool>,
    },
    /// Replay retained v1/v2 preparation history, not current-source or durability assessment.
    History {
        #[arg(default_value = ".", value_parser=clap::builder::OsStringValueParser::new().map(PathBuf::from))]
        workspace: PathBuf,
        #[arg(long, required = true)]
        json: bool,
    },
}

#[derive(clap::Args)]
struct ExecutionWriteFlags {
    #[arg(long, required = true, action = clap::ArgAction::Append, allow_negative_numbers = true)]
    expect_execution_revision: Vec<String>,
    #[arg(long, required = true, action = clap::ArgAction::Append, allow_negative_numbers = true)]
    request_id: Vec<String>,
    /// Emit JSON instead of the default human-readable preparation report.
    #[arg(long, action = clap::ArgAction::Append, num_args = 0, default_missing_value = "true")]
    json: Vec<bool>,
}

impl ExecutionWriteFlags {
    fn borrowed<'a>(&'a self, tasks: &'a [String]) -> execution::WriteOptions<'a> {
        execution::WriteOptions {
            expected_execution_revision: self
                .expect_execution_revision
                .last()
                .map(String::as_str)
                .unwrap_or(""),
            expected_tasks_revision: tasks.last().map(String::as_str),
            request_id: self.request_id.last().map(String::as_str).unwrap_or(""),
            json: !self.json.is_empty(),
        }
    }
}

#[derive(Subcommand)]
enum State {
    #[command(infer_long_args = true, args_override_self = true)]
    Inspect {
        #[arg(default_value = ".", allow_negative_numbers = true, value_parser=clap::builder::OsStringValueParser::new().map(PathBuf::from))]
        workspace: PathBuf,
        #[arg(long)]
        json: bool,
    },
    #[command(infer_long_args = true, args_override_self = true)]
    ImportTasks {
        #[arg(default_value = ".", allow_negative_numbers = true, value_parser=clap::builder::OsStringValueParser::new().map(PathBuf::from))]
        workspace: PathBuf,
        #[arg(long, allow_negative_numbers = true)]
        expect_revision: String,
        #[arg(long)]
        json: bool,
    },
    #[command(infer_long_args = true, args_override_self = true,
        group(ArgGroup::new("recovery_mode").required(true).multiple(false)
            .args(["repair_projection", "resume_import", "abort_import"])))]
    RecoverTasks {
        #[arg(default_value = ".", allow_negative_numbers = true, value_parser=clap::builder::OsStringValueParser::new().map(PathBuf::from))]
        workspace: PathBuf,
        #[arg(long)]
        repair_projection: bool,
        #[arg(long)]
        resume_import: bool,
        #[arg(long)]
        abort_import: bool,
        #[arg(long, allow_negative_numbers = true)]
        expect_revision: Option<String>,
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand)]
enum Task {
    Attempt {
        #[command(subcommand)]
        command: Attempt,
    },
    Graph {
        #[command(subcommand)]
        command: Graph,
    },
    #[command(infer_long_args = true)]
    Add {
        #[arg(value_name = "WORKSPACE_OR_TITLE", required = true, num_args = 1.., allow_negative_numbers = true, value_parser=clap::builder::OsStringValueParser::new().map(PathBuf::from))]
        items: Vec<PathBuf>,
        #[arg(long, action = clap::ArgAction::Append, num_args = 1, allow_negative_numbers = true)]
        owner: Vec<String>,
        #[arg(long, action = clap::ArgAction::Append, num_args = 1, allow_negative_numbers = true)]
        notes: Vec<String>,
        #[arg(long, action = clap::ArgAction::Append, num_args = 1, allow_negative_numbers = true)]
        expect_revision: Vec<String>,
        #[arg(long, action = clap::ArgAction::Append, num_args = 1, allow_negative_numbers = true)]
        request_id: Vec<String>,
        #[arg(long, action = clap::ArgAction::Append, num_args = 0, default_missing_value = "true")]
        json: Vec<bool>,
    },
    #[command(infer_long_args = true)]
    Assign {
        #[arg(value_name = "WORKSPACE_OR_SELECTOR", required = true, num_args = 1.., allow_negative_numbers = true, value_parser=clap::builder::OsStringValueParser::new().map(PathBuf::from))]
        items: Vec<PathBuf>,
        #[arg(long, action = clap::ArgAction::Append, num_args = 1, allow_negative_numbers = true)]
        expect_revision: Vec<String>,
        #[arg(long, action = clap::ArgAction::Append, num_args = 1, allow_negative_numbers = true)]
        request_id: Vec<String>,
        #[arg(long, action = clap::ArgAction::Append, num_args = 0, default_missing_value = "true")]
        json: Vec<bool>,
    },
    #[command(infer_long_args = true, args_override_self = true)]
    List {
        #[arg(default_value = ".", allow_negative_numbers = true, value_parser=clap::builder::OsStringValueParser::new().map(PathBuf::from))]
        workspace: PathBuf,
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand)]
enum Attempt {
    /// Freeze local preparation from an intent or graph; does NOT dispatch or start a process.
    #[command(infer_long_args = true,
        group(ArgGroup::new("preparation_input").required(true).multiple(false)
            .args(["intent", "graph_revision"])))]
    Prepare {
        #[arg(value_name = "WORKSPACE_OR_TASK_ID", required = true, num_args = 1..=2, allow_negative_numbers = true, value_parser=clap::builder::OsStringValueParser::new().map(PathBuf::from))]
        items: Vec<PathBuf>,
        #[arg(long, value_name = "FILE", action = clap::ArgAction::Append, allow_negative_numbers = true, value_parser=clap::builder::OsStringValueParser::new().map(PathBuf::from))]
        intent: Vec<PathBuf>,
        #[arg(long, value_name = "REV", action = clap::ArgAction::Append, allow_negative_numbers = true)]
        graph_revision: Vec<String>,
        #[arg(long, required = true, action = clap::ArgAction::Append, allow_negative_numbers = true)]
        expect_tasks_revision: Vec<String>,
        #[command(flatten)]
        options: ExecutionWriteFlags,
    },
    /// Record preparation cancellation; does not stop a process or grant execution permission.
    #[command(infer_long_args = true)]
    Cancel {
        #[arg(value_name = "WORKSPACE_OR_ATTEMPT_ID", required = true, num_args = 1..=2, allow_negative_numbers = true, value_parser=clap::builder::OsStringValueParser::new().map(PathBuf::from))]
        items: Vec<PathBuf>,
        #[arg(long, required = true, action = clap::ArgAction::Append, allow_negative_numbers = true)]
        reason: Vec<String>,
        #[arg(long, required = true, action = clap::ArgAction::Append, allow_negative_numbers = true)]
        expect_execution_revision: Vec<String>,
        #[arg(long, required = true, action = clap::ArgAction::Append, allow_negative_numbers = true)]
        request_id: Vec<String>,
        #[arg(long, action = clap::ArgAction::Append, num_args = 0, default_missing_value = "true")]
        json: Vec<bool>,
    },
    /// List frozen preparations with source diagnostics, never execution permission.
    #[command(infer_long_args = true)]
    List {
        #[arg(default_value = ".", allow_negative_numbers = true, value_parser=clap::builder::OsStringValueParser::new().map(PathBuf::from))]
        workspace: PathBuf,
        #[arg(long, action = clap::ArgAction::Append, allow_negative_numbers = true)]
        task: Vec<String>,
        #[arg(long, action = clap::ArgAction::Append, num_args = 0, default_missing_value = "true")]
        json: Vec<bool>,
    },
    /// Inspect one preparation; optional workspace precedes the required attempt ID.
    #[command(infer_long_args = true)]
    Inspect {
        #[arg(value_name = "WORKSPACE_OR_ATTEMPT_ID", required = true, num_args = 1..=2, allow_negative_numbers = true, value_parser=clap::builder::OsStringValueParser::new().map(PathBuf::from))]
        items: Vec<PathBuf>,
        #[arg(long, action = clap::ArgAction::Append, num_args = 0, default_missing_value = "true")]
        json: Vec<bool>,
    },
}

#[derive(Subcommand)]
enum Graph {
    /// Propose a frozen graph document for preparation review; never schedules work.
    #[command(infer_long_args = true)]
    Propose {
        #[arg(default_value = ".", allow_negative_numbers = true, value_parser=clap::builder::OsStringValueParser::new().map(PathBuf::from))]
        workspace: PathBuf,
        #[arg(long, required = true, value_name = "FILE", action = clap::ArgAction::Append, allow_negative_numbers = true, value_parser=clap::builder::OsStringValueParser::new().map(PathBuf::from))]
        document: Vec<PathBuf>,
        #[arg(long, required = true, action = clap::ArgAction::Append, allow_negative_numbers = true)]
        expect_tasks_revision: Vec<String>,
        #[command(flatten)]
        options: ExecutionWriteFlags,
    },
    /// Record graph review for preparation, not permission to dispatch work.
    #[command(infer_long_args = true)]
    Decide {
        #[arg(value_name = "WORKSPACE_OR_GRAPH_REVISION", required = true, num_args = 1..=2, allow_negative_numbers = true, value_parser=clap::builder::OsStringValueParser::new().map(PathBuf::from))]
        items: Vec<PathBuf>,
        #[arg(long, required = true, action = clap::ArgAction::Append, value_parser = ["approve", "changes-requested"])]
        decision: Vec<String>,
        #[arg(long, required = true, action = clap::ArgAction::Append, allow_negative_numbers = true)]
        reason: Vec<String>,
        #[arg(long, required = true, action = clap::ArgAction::Append, allow_negative_numbers = true)]
        expect_graph_digest: Vec<String>,
        #[arg(long, action = clap::ArgAction::Append, allow_negative_numbers = true)]
        expect_tasks_revision: Vec<String>,
        #[command(flatten)]
        options: ExecutionWriteFlags,
    },
    /// Inspect a retained graph and current-source assessment; never schedules work.
    #[command(infer_long_args = true)]
    Inspect {
        #[arg(value_name = "WORKSPACE_OR_GRAPH_REVISION", num_args = 0.., allow_negative_numbers = true, value_parser=clap::builder::OsStringValueParser::new().map(PathBuf::from))]
        items: Vec<PathBuf>,
        #[arg(long, action = clap::ArgAction::Append, num_args = 0, default_missing_value = "true")]
        json: Vec<bool>,
    },
    /// Export a fully validated frozen graph without loading current source or locks.
    #[command(infer_long_args = true)]
    Export {
        #[arg(value_name = "WORKSPACE_OR_GRAPH_REVISION", required = true, num_args = 1..=2, allow_negative_numbers = true, value_parser=clap::builder::OsStringValueParser::new().map(PathBuf::from))]
        items: Vec<PathBuf>,
        #[arg(long, action = clap::ArgAction::Append, num_args = 0, default_missing_value = "true")]
        json: Vec<bool>,
    },
}

#[derive(Subcommand)]
enum Handoff {
    #[command(infer_long_args = true, args_override_self = true)]
    Collect {
        workspace: PathBuf,
        #[arg(long)]
        file: PathBuf,
        #[arg(long)]
        expect_sha256: String,
        #[arg(long)]
        expect_tasks_revision: String,
        #[arg(long)]
        json: bool,
    },
    #[command(infer_long_args = true, args_override_self = true)]
    Validate {
        file: PathBuf,
        #[arg(long)]
        json: bool,
    },
    #[command(infer_long_args = true, args_override_self = true)]
    Inspect {
        workspace: PathBuf,
        collection_id: String,
        #[arg(long)]
        json: bool,
    },
    #[command(infer_long_args = true, args_override_self = true)]
    List {
        workspace: PathBuf,
        #[arg(long)]
        task: Option<String>,
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand)]
enum Observer {
    /// Validate configuration without contacting endpoints or starting a server.
    Check {
        #[arg(long)]
        config: PathBuf,
    },
    /// Serve Coven Web on loopback behind a trusted Tailscale Serve proxy.
    Serve {
        #[arg(long)]
        config: PathBuf,
    },
    /// Perform one bounded local read; accepts a closed JSON request on stdin.
    Probe {
        #[arg(long)]
        socket: String,
        #[arg(long, value_parser = ["directory_inventory_v1"])]
        require_profile: Option<String>,
    },
}

#[derive(Subcommand)]
enum Coordination {
    /// Explicit cooperative local-operator mutation of the separate authority.
    Apply {
        #[arg(long)]
        workspace: PathBuf,
        #[arg(long)]
        request: PathBuf,
        #[arg(long)]
        operator: String,
        #[arg(long)]
        trust_local_operator: bool,
    },
    /// Read-only derived planning/operational view; never repairs or initializes.
    Progress {
        #[arg(long)]
        workspace: PathBuf,
        #[arg(long)]
        request: PathBuf,
    },
    /// Read the immutable decision for the original local request key.
    Lookup {
        #[arg(long)]
        workspace: PathBuf,
        #[arg(long)]
        request: PathBuf,
    },
}

#[derive(Clone, Copy, clap::ValueEnum)]
enum JobWorkflow {
    #[value(name = "implement-review")]
    ImplementReview,
    #[value(name = "review")]
    Review,
}

#[derive(Subcommand)]
enum Job {
    /// Run an agent job. May use paid providers and modify files; --dry-run previews.
    #[command(group(clap::ArgGroup::new("job_task_input").args(["prompt_file", "prompt"]).required(true).multiple(false)))]
    Run {
        /// Existing project directory; Coven initialization is not required.
        #[arg(default_value = ".")]
        workspace: PathBuf,
        /// Existing prompt file; relative paths use the current working directory, not the workspace.
        #[arg(long)]
        prompt_file: Option<PathBuf>,
        /// Literal inline task; visible in process arguments/shell history. Use --prompt-file to avoid that exposure.
        #[arg(long, allow_hyphen_values = false)]
        prompt: Option<String>,
        /// Copy a saved answer as untrusted input for a fresh job, not a resume or parent selection.
        #[arg(long = "from", value_name = "JOB_ID")]
        from_job: Option<String>,
        /// Agent to run, discovered on PATH. Djinn is the default.
        #[arg(long, value_enum, default_value = "djinn")]
        agent: coven::jobs::Agent,
        /// 1 is a single job; 2 runs two parallel contributors then synthesis, up to 3 direct agent jobs sharing the workspace.
        #[arg(long, default_value_t = 1, value_parser = clap::value_parser!(u8).range(1..=2))]
        workers: u8,
        /// Implement then review, or review existing dirty changes only; report completion is not acceptance or verification.
        #[arg(long, value_enum, conflicts_with = "workers")]
        workflow: Option<JobWorkflow>,
        /// Validate and preview without launching the agent or creating job data.
        #[arg(long)]
        dry_run: bool,
        /// Emit only the retained JSON metadata, without progress or answer text.
        #[arg(long)]
        json: bool,
        #[arg(long, default_value_t = 600)]
        timeout_seconds: u64,
        #[arg(long, default_value_t = 4 * 1024 * 1024)]
        max_output_bytes: usize,
    },
    /// Read a retained job record only; never resumes or retries execution.
    Show {
        #[arg(value_name = "ID_OR_PATH")]
        job_directory: PathBuf,
        /// Emit only the original JSON record, without reading answer text.
        #[arg(long)]
        json: bool,
    },
    /// Inspect recorded child associations only; never checks live processes or resumes jobs.
    Children {
        #[arg(value_name = "ID_OR_PATH")]
        job_directory: PathBuf,
        #[arg(long)]
        json: bool,
    },
    /// List bounded metadata from the central job store; never starts an agent.
    List {
        #[arg(long, default_value_t = 50, value_parser = clap::value_parser!(u16).range(1..=256))]
        limit: u16,
        #[arg(long)]
        json: bool,
    },
    /// Open a central job ID in nvim with inherited terminal I/O.
    Open { job_id: String },
    /// Probe the actual owner and retained status for a central job ID.
    Status {
        job_id: String,
        #[arg(long)]
        json: bool,
    },
    /// Request cancellation from the actual owner; a receipt is not termination proof.
    Cancel {
        job_id: String,
        #[arg(long)]
        json: bool,
    },
    /// Remove one central job's retained artifacts by default; use --dry-run for a read-only preview.
    Remove {
        #[arg(value_name = "JOB_ID", value_parser = job_removal_id)]
        job_id: String,
        /// Preview only: do not retire or purge the selected job.
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        json: bool,
    },
    /// Move historical workspace job directories into the selected central store.
    Migrate {
        workspace: PathBuf,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        json: bool,
    },
}

fn job_removal_id(value: &str) -> std::result::Result<String, &'static str> {
    if (5..=80).contains(&value.len())
        && value.starts_with("job-")
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
    {
        Ok(value.to_owned())
    } else {
        Err("removal requires one central job ID (job-...), not a path, attempt ID, or selector")
    }
}

fn run(cli: Cli) -> Result<TaskOutput> {
    let report = match cli.command {
        Command::Attempt { command } => {
            return match run_attempt(command) {
                Ok(output) => Ok(output),
                Err(error) => match attempt_failure(error.code()) {
                    Some(output) => Ok(output),
                    None => Err(error),
                },
            };
        }
        Command::Job { command } => {
            if let Job::Run {
                prompt_file,
                prompt,
                workers,
                workflow,
                ..
            } = &command
            {
                if prompt_file.is_some() == prompt.is_some()
                    || (workflow.is_some() && *workers != 1)
                {
                    return Err(coven::Error::invalid_cli_arguments());
                }
            }
            let store_root = coven::jobs::default_store_root()?;
            let (stdout, exit_code) = match command {
                Job::Run {
                    workspace,
                    prompt_file,
                    prompt,
                    from_job,
                    agent,
                    workers,
                    workflow,
                    dry_run,
                    json,
                    timeout_seconds,
                    max_output_bytes,
                } => {
                    let task = match (prompt_file, prompt) {
                        (Some(path), None) => coven::jobs::TaskInput::File(path),
                        (None, Some(text)) => coven::jobs::TaskInput::Inline(text),
                        _ => return Err(coven::Error::invalid_cli_arguments()),
                    };
                    let requested_task = task.clone();
                    let requested_source = from_job.clone();
                    let options = coven::jobs::RunOptions {
                        workspace,
                        store_root,
                        task,
                        from_job,
                        agent,
                        executable: None,
                        inherited_context: std::env::var_os(coven::jobs::JOB_CONTEXT_ENV),
                        execute: !dry_run,
                        timeout_seconds,
                        max_output_bytes,
                    };
                    let mut progress = coven::jobs::StderrProgress::new();
                    let result = if workflow.is_some() || workers == 2 {
                        let managed = coven::jobs::ManagedRunOptions {
                            leaf: options,
                            coven_executable: std::env::current_exe()?,
                        };
                        match workflow {
                            Some(JobWorkflow::ImplementReview) => {
                                if json {
                                    coven::jobs::run_implement_review(&managed)
                                } else {
                                    coven::jobs::run_implement_review_with_progress(
                                        &managed,
                                        &mut |event| progress.observe(event),
                                    )
                                }
                            }
                            Some(JobWorkflow::Review) => {
                                if json {
                                    coven::jobs::run_review(&managed)
                                } else {
                                    coven::jobs::run_review_with_progress(&managed, &mut |event| {
                                        progress.observe(event)
                                    })
                                }
                            }
                            None => {
                                if json {
                                    coven::jobs::run_managed(&managed)
                                } else {
                                    coven::jobs::run_managed_with_progress(&managed, &mut |event| {
                                        progress.observe(event)
                                    })
                                }
                            }
                        }
                    } else if json {
                        coven::jobs::run(&options)
                    } else {
                        coven::jobs::run_with_progress(&options, &mut |event| {
                            progress.observe(event)
                        })
                    };
                    let report = match result {
                        Ok(report) => report,
                        Err(error) => {
                            let source_failure = requested_source
                                .as_deref()
                                .and_then(|id| job_source_failure(error.code(), id));
                            return match source_failure
                                .or_else(|| job_task_failure(&error, &requested_task))
                                .or_else(|| job_implement_review_failure(error.code(), workflow))
                            {
                                Some(output) => Ok(output),
                                None => Err(error),
                            };
                        }
                    };
                    let mut stdout = if json {
                        serde_json::to_string_pretty(&report.summary)?
                    } else {
                        let mut text = coven::jobs::render_human(&report);
                        if let Some(warning) = coven::jobs::render_lineage_warning(&report.summary)
                        {
                            text.push('\n');
                            text.push_str(&warning);
                        }
                        text
                    };
                    if !json && progress.failed() {
                        stdout.push_str(
                            "\nNote: progress output unavailable; job outcome is unchanged.",
                        );
                    }
                    (stdout, report.cli_exit_code)
                }
                Job::Show {
                    job_directory,
                    json,
                } => {
                    let stdout = if json {
                        serde_json::to_string_pretty(&coven::jobs::show_in(
                            &store_root,
                            &job_directory,
                        )?)?
                    } else {
                        coven::jobs::render_human(&coven::jobs::show_with_answer_in(
                            &store_root,
                            &job_directory,
                        )?)
                    };
                    (stdout, 0)
                }
                Job::Children {
                    job_directory,
                    json,
                } => {
                    let summary = coven::jobs::children_in(&store_root, &job_directory)?;
                    let exit_code = job_inspection_exit(&summary);
                    let stdout = if json {
                        serde_json::to_string_pretty(&summary)?
                    } else {
                        coven::jobs::render_children_human(&summary)
                    };
                    (stdout, exit_code)
                }
                Job::List { limit, json } => {
                    let summary = coven::jobs::list_in(&store_root, usize::from(limit))?;
                    let exit_code = job_inspection_exit(&summary);
                    let stdout = if json {
                        serde_json::to_string_pretty(&summary)?
                    } else {
                        coven::jobs::render_list_human(&summary)
                    };
                    (stdout, exit_code)
                }
                Job::Open { job_id } => {
                    (String::new(), coven::jobs::open_in(&store_root, &job_id)?)
                }
                Job::Status { job_id, json } => {
                    let summary = coven::jobs::status_in(&store_root, &job_id)?;
                    let exit_code = job_inspection_exit(&summary);
                    let stdout = if json {
                        serde_json::to_string_pretty(&summary)?
                    } else {
                        coven::jobs::render_status_human(&summary)
                    };
                    (stdout, exit_code)
                }
                Job::Cancel { job_id, json } => {
                    let summary = coven::jobs::cancel_in(&store_root, &job_id)?;
                    let exit_code = job_inspection_exit(&summary);
                    let stdout = if json {
                        serde_json::to_string_pretty(&summary)?
                    } else {
                        coven::jobs::render_cancel_human(&summary)
                    };
                    (stdout, exit_code)
                }
                Job::Remove {
                    job_id,
                    dry_run,
                    json,
                } => {
                    let report = match coven::jobs::remove(&coven::jobs::RemoveOptions {
                        store_root,
                        attempt_store_root: coven::jobs::attempts::default_store_root()?,
                        job_id,
                        apply: !dry_run,
                    }) {
                        Ok(report) => report,
                        Err(error) => {
                            return match job_removal_failure(error.code()) {
                                Some(output) => Ok(output),
                                None => Err(error),
                            };
                        }
                    };
                    let exit_code = if report["cli_exit_code"].as_u64() == Some(0) {
                        0
                    } else {
                        1
                    };
                    let stdout = if json {
                        serde_json::to_string_pretty(&report)?
                    } else {
                        coven::jobs::render_removal_human(&report)
                    };
                    (stdout, exit_code)
                }
                Job::Migrate {
                    workspace,
                    dry_run,
                    json,
                } => {
                    let summary = coven::jobs::migrate_in(&store_root, &workspace, dry_run)?;
                    let exit_code = job_inspection_exit(&summary);
                    let stdout = if json {
                        serde_json::to_string_pretty(&summary)?
                    } else {
                        coven::jobs::render_migration_human(&summary)
                    };
                    (stdout, exit_code)
                }
            };
            return Ok(TaskOutput {
                stdout,
                warnings: Vec::new(),
                exit_code,
            });
        }
        Command::Coordination { command } => {
            return Ok(match command {
                Coordination::Apply {
                    workspace,
                    request,
                    operator,
                    trust_local_operator,
                } => coven::coordination::command(
                    "apply",
                    &workspace,
                    &request,
                    Some(&operator),
                    trust_local_operator,
                ),
                Coordination::Progress { workspace, request } => {
                    coven::coordination::command("progress", &workspace, &request, None, false)
                }
                Coordination::Lookup { workspace, request } => {
                    coven::coordination::command("lookup", &workspace, &request, None, false)
                }
            });
        }
        Command::Observer { command } => {
            let value = match command {
                Observer::Check { config } => {
                    coven::observer::Config::load(&config)?;
                    serde_json::json!({"contract":"coven.fleet-observer.v1","configuration":"valid"})
                }
                Observer::Serve { config } => {
                    let config = coven::observer::Config::load(&config)?;
                    coven::observer::http::serve(config)?;
                    serde_json::json!({"stopped":true})
                }
                Observer::Probe {
                    socket,
                    require_profile,
                } => {
                    use std::io::Read;
                    let mut input = Vec::new();
                    std::io::stdin().take(4097).read_to_end(&mut input)?;
                    if input.len() > 4096 {
                        return Err(coven::Error::invalid_cli_arguments());
                    }
                    coven::observer::probe_response_required(
                        &socket,
                        &input,
                        require_profile.as_deref(),
                    )
                }
            };
            return Ok(TaskOutput {
                stdout: format!("{}\n", serde_json::to_string(&value)?),
                warnings: Vec::new(),
                exit_code: 0,
            });
        }
        Command::Doctor { command } => match command {
            Doctor::Status { json } => return coven::doctor::status_arguments(json),
        },
        Command::Integration { command } => {
            use coven::integration_setup::Operation;
            let (operation, options) = match command {
                Integration::Plan(options) => (Operation::Plan, options),
                Integration::Enable(options) => (Operation::Enable, options),
                Integration::Disable(options) => (Operation::Disable, options),
                Integration::Runtime { state_root, json } => {
                    return coven::integration_runtime::runtime_arguments(
                        state_root.as_deref(),
                        json,
                    );
                }
            };
            return coven::integration_setup::arguments(
                &coven::integration_setup::Request {
                    operation,
                    kitsune_config: options.kitsune_config,
                    executable: options.executable,
                    state_root: options.state_root,
                    apply: options.apply,
                },
                options.json,
            );
        }
        Command::Session { command } => {
            return match command {
                Session::Recovery { command } => match command {
                    SessionRecovery::Inspect { workspace, json } => {
                        coven::session_recovery::inspect(&workspace, json)
                    }
                    SessionRecovery::Run {
                        workspace,
                        file,
                        socket,
                        expect_recovery_revision,
                        execute,
                        json,
                    } => coven::session_recovery::run(
                        &coven::session_recovery::Request {
                            workspace,
                            file,
                            socket,
                            expect_recovery_revision,
                            execute,
                        },
                        json,
                    ),
                },
                Session::List { options } => coven::session_inspection::arguments(
                    &options.request(None, None)?,
                    options.json,
                    false,
                ),
                Session::Inspect {
                    options,
                    pane,
                    expected_terminal,
                } => coven::session_inspection::arguments(
                    &options.request(Some(pane), expected_terminal)?,
                    options.json,
                    true,
                ),
                Session::Watch {
                    options,
                    pane,
                    expected_terminal,
                    duration,
                    interval,
                } => coven::session_watch::arguments(
                    &options.request(pane, expected_terminal)?,
                    duration,
                    interval,
                    options.json,
                    &mut std::io::stdout().lock(),
                ),
                Session::Start { options } => coven::interactive_sessions::arguments(
                    &options.request(coven::interactive_sessions::Operation::Start, None),
                    options.output.json,
                ),
                Session::Resume { options, session } => coven::interactive_sessions::arguments(
                    &options.request(
                        coven::interactive_sessions::Operation::Resume,
                        Some(session),
                    ),
                    options.output.json,
                ),
                Session::PlanResume {
                    runtime,
                    source,
                    session_kind,
                    session,
                    executable,
                    json,
                } => coven::session_resume_plans::arguments(
                    &coven::session_resume_plans::Request {
                        runtime,
                        source,
                        session_kind: match session_kind {
                            ResumeReferenceKind::Id => coven::session_resume_plans::SessionKind::Id,
                            ResumeReferenceKind::Path => {
                                coven::session_resume_plans::SessionKind::Path
                            }
                        },
                        session,
                        executable,
                    },
                    json,
                ),
                Session::PromptCapabilities {
                    native_socket,
                    output,
                } => coven::session_prompts::capabilities_arguments(
                    &native_socket,
                    output.timeout,
                    output.json,
                ),
                Session::Prompt {
                    workspace,
                    native_socket,
                    expected_runtime,
                    session,
                    request_id,
                    prompt_file,
                    execute,
                    output,
                } => coven::session_prompts::prompt_arguments(
                    &coven::session_prompts::Request {
                        workspace,
                        native_socket,
                        expected_runtime,
                        session,
                        request_id,
                        prompt_file,
                        execute,
                        timeout: output.timeout,
                    },
                    output.json,
                ),
            };
        }
        Command::Group { command } => {
            let result = match command {
                Group::Create {
                    target,
                    name,
                    expect_revision,
                    json,
                } => group_commands::create(
                    &target.workspace,
                    &target.group,
                    name.as_deref(),
                    expect_revision.as_deref(),
                    json,
                ),
                Group::List { workspace, json } => group_commands::list(&workspace, json),
                Group::Remove { member } => group_commands::remove(
                    &member.target.workspace,
                    &member.target.group,
                    &member.member,
                    member.expect_revision.as_deref(),
                    member.json,
                ),
                Group::DetachLive { member } => group_commands::detach(
                    &member.target.workspace,
                    &member.target.group,
                    &member.member,
                    member.expect_revision.as_deref(),
                    member.json,
                ),
                Group::Add {
                    member,
                    role,
                    socket,
                    pane,
                    process_evidence,
                    rebind,
                } => group_commands::add(
                    &member.target.workspace,
                    group_commands::AddRequest {
                        group: &member.target.group,
                        member: &member.member,
                        role: &role,
                        socket: &socket,
                        pane: &pane,
                        process_evidence,
                        rebind,
                        expected_revision: member.expect_revision.as_deref(),
                    },
                    member.json,
                ),
                Group::AttachLive {
                    member,
                    source,
                    reattach,
                } => group_commands::attach(
                    &member.target.workspace,
                    coven::group_live::AttachRequest {
                        group: &member.target.group,
                        member: &member.member,
                        file: &source.file,
                        runtime: &source.runtime,
                        instance: &source.instance,
                        session: &source.session,
                        reattach,
                        expected_revision: member.expect_revision.as_deref(),
                        timeout: source.timeout,
                    },
                    member.json,
                ),
                Group::Status {
                    target,
                    member,
                    timeout,
                    json,
                } => group_commands::status(
                    &target.workspace,
                    &target.group,
                    member.as_deref(),
                    timeout,
                    json,
                ),
                Group::Publish {
                    target,
                    socket,
                    source,
                    duration,
                    live,
                    json,
                } => group_commands::publish(
                    &coven::group_publisher::Request {
                        workspace: target.workspace,
                        group: target.group,
                        socket,
                        source,
                        duration: duration
                            .try_into()
                            .map_err(|_| coven::Error::invalid_cli_arguments())?,
                        live,
                    },
                    json,
                ),
                Group::Present {
                    target,
                    socket,
                    source,
                    duration,
                    json,
                } => {
                    return coven::group_presenter::arguments(
                        &coven::group_presenter::Request {
                            workspace: target.workspace,
                            group: target.group,
                            socket,
                            source,
                            duration: duration
                                .try_into()
                                .map_err(|_| coven::Error::invalid_cli_arguments())?,
                        },
                        json,
                    );
                }
            }?;
            return Ok(command_output(result.body, result.exit_code));
        }
        Command::Observe {
            command:
                Observe::Kitsune {
                    socket,
                    process_pane,
                    compare_agents,
                    timeout,
                    max_response_bytes,
                    json,
                },
        } => {
            let max_response_bytes: usize = max_response_bytes
                .try_into()
                .map_err(|_| coven::Error::invalid_cli_arguments())?;
            if compare_agents {
                return coven::kitsune_comparison::arguments(
                    &coven::kitsune_comparison::Request {
                        socket,
                        timeout,
                        max_response_bytes,
                    },
                    json,
                );
            }
            let result = group_commands::observe_kitsune(
                &coven::kitsune_observation::Request {
                    socket,
                    process_pane,
                    timeout,
                    max_response_bytes,
                },
                json,
            )?;
            return Ok(command_output(result.body, result.exit_code));
        }
        Command::Observe {
            command: Observe::DjinnLive { source, json },
        } => {
            let result = group_commands::observe_live(
                &coven::djinn_live_observation::Request {
                    file: source.file,
                    runtime: source.runtime,
                    instance: source.instance,
                    session: source.session,
                    timeout: source.timeout,
                },
                json,
            )?;
            return Ok(command_output(result.body, result.exit_code));
        }
        Command::Standup { workspace } => {
            let result = runtime::standup(&workspace)?;
            return Ok(command_output(result.body, result.exit_code));
        }
        Command::Bootstrap { workspace } => {
            let result = runtime::bootstrap(&workspace)?;
            return Ok(command_output(result.body, result.exit_code));
        }
        Command::Console { workspace } => {
            return Ok(command_output(String::new(), console::run(&workspace)?));
        }
        Command::Lead {
            items,
            clear,
            message,
        } => {
            let (workspace, items) = workspace::split_optional_workspace(&items)?;
            let result = lead::command(
                &workspace,
                lead_operation(items, !clear.is_empty())?,
                message.last().map(String::as_str),
            )?;
            return Ok(TaskOutput {
                stdout: result.body,
                warnings: result.warnings,
                exit_code: result.exit_code,
            });
        }
        command @ (Command::Plan { .. } | Command::Up { .. } | Command::Restart { .. }) => {
            let (workspace, action) = match command {
                Command::Plan { workspace } => (workspace, runtime::RuntimeAction::Plan),
                Command::Up {
                    workspace,
                    replace: false,
                } => (workspace, runtime::RuntimeAction::Up),
                Command::Up {
                    workspace,
                    replace: true,
                }
                | Command::Restart { workspace } => (workspace, runtime::RuntimeAction::Restart),
                _ => unreachable!(),
            };
            let result = runtime::lifecycle(&workspace, action)?;
            return Ok(command_output(result.body, result.exit_code));
        }
        Command::Agent {
            command:
                Agent::Run {
                    workspace,
                    socket,
                    kitsune_socket,
                    source,
                    json,
                },
        } => {
            return coven::agent_management_presentation::run_arguments(
                &coven::agent_management::RunRequest { workspace, socket },
                &coven::agent_management_presentation::PresentationRequest {
                    socket: kitsune_socket,
                    source,
                },
                json,
            );
        }
        Command::Agent {
            command: Agent::ReportNative { endpoint, json },
        } => {
            return coven::agent_management::native_report_arguments(&endpoint.resolve()?, json);
        }
        Command::Agent {
            command:
                Agent::ReportFact {
                    endpoint,
                    provider,
                    event,
                    json,
                    best_effort,
                },
        } => {
            #[cfg(unix)]
            let result = endpoint.resolve().and_then(|socket| {
                coven::agent_management::facts::report_arguments(&socket, &provider, &event, json)
            });
            #[cfg(not(unix))]
            let result: Result<TaskOutput> = {
                let _ = (endpoint, provider, event, json);
                Err(coven::Error::invalid_cli_arguments())
            };
            if best_effort {
                if result.is_err() {
                    eprintln!("coven: native hook fact report failed; not retried");
                }
                return Ok(TaskOutput {
                    stdout: String::new(),
                    warnings: Vec::new(),
                    exit_code: 0,
                });
            }
            if json {
                return match result {
                    Ok(output) => Ok(output),
                    Err(error) => Ok(TaskOutput {
                        stdout: serde_json::json!({"type":"error","contract":"coven.provider-facts.v1","error":{"code":error.code()}}).to_string(),
                        warnings: Vec::new(),
                        exit_code: 1,
                    }),
                };
            }
            return result;
        }
        Command::Agent {
            command:
                Agent::NativeHooks {
                    command:
                        NativeHooks::Plan {
                            provider,
                            executable,
                            config_root,
                            endpoint,
                            json,
                        },
                },
        } => {
            #[cfg(unix)]
            {
                // A generated --from-kitsune handler must resolve its route at invocation.
                let route = if endpoint.from_kitsune {
                    let mut args = vec!["--from-kitsune".to_owned()];
                    if let Some(root) = endpoint.state_root {
                        args.extend([
                            "--state-root".into(),
                            root.to_str()
                                .ok_or_else(coven::Error::invalid_cli_arguments)?
                                .into(),
                        ]);
                    }
                    args
                } else {
                    vec![
                        "--socket".into(),
                        endpoint
                            .socket
                            .ok_or_else(coven::Error::invalid_cli_arguments)?,
                    ]
                };
                return coven::agent_management::facts::plan(
                    &provider,
                    &executable,
                    &config_root,
                    &route,
                    json,
                );
            }
            #[cfg(not(unix))]
            {
                let _ = (provider, executable, config_root, endpoint, json);
                return Err(coven::Error::invalid_cli_arguments());
            }
        }
        Command::Agent {
            command: Agent::AttachmentTarget { endpoint, json },
        } => {
            if !endpoint.from_kitsune {
                return Err(coven::Error::invalid_cli_arguments());
            }
            return coven::agent_management::attachment_target_arguments(
                endpoint.state_root.as_deref(),
                json,
            );
        }
        Command::Agent {
            command: Agent::ReportAttachment { endpoint, json },
        } => {
            if !endpoint.from_kitsune {
                return Err(coven::Error::invalid_cli_arguments());
            }
            return coven::agent_management::attachment_report_arguments(
                endpoint.state_root.as_deref(),
                json,
            );
        }
        Command::Agent {
            command: Agent::Observations { endpoint, json },
        } => {
            return coven::agent_management::observations_arguments(&endpoint.resolve()?, json);
        }
        Command::Agent {
            command: Agent::Attention { command },
        } => {
            return match command {
                Attention::List { endpoint, json } => {
                    coven::agent_management::attention_list_arguments(&endpoint.resolve()?, json)
                }
                Attention::Acknowledge {
                    observation,
                    endpoint,
                    expected_epoch,
                    expected_revision,
                    apply,
                    json,
                } => coven::agent_management::attention_ack_arguments(
                    &endpoint.resolve()?,
                    &observation,
                    &expected_epoch,
                    &expected_revision,
                    apply,
                    json,
                ),
            };
        }
        Command::Agent {
            command:
                Agent::Associate {
                    options,
                    kitsune_socket,
                    terminal,
                    apply,
                },
        } => {
            let socket = options.endpoint.resolve()?;
            return coven::agent_navigation::associate_arguments(
                &coven::agent_navigation::Selection {
                    socket: &socket,
                    observation: &options.observation,
                    expected_epoch: &options.expected_epoch,
                    expected_revision: options.expected_revision.as_deref(),
                },
                &kitsune_socket,
                &terminal,
                apply,
                options.json,
            );
        }
        Command::Agent {
            command: Agent::Dissociate { options, apply },
        } => {
            let socket = options.endpoint.resolve()?;
            return coven::agent_navigation::dissociate_arguments(
                &coven::agent_navigation::Selection {
                    socket: &socket,
                    observation: &options.observation,
                    expected_epoch: &options.expected_epoch,
                    expected_revision: options.expected_revision.as_deref(),
                },
                apply,
                options.json,
            );
        }
        Command::Agent {
            command: Agent::Focus { options, execute },
        } => {
            let socket = options.endpoint.resolve()?;
            return coven::agent_navigation::focus_arguments(
                &coven::agent_navigation::Selection {
                    socket: &socket,
                    observation: &options.observation,
                    expected_epoch: &options.expected_epoch,
                    expected_revision: options.expected_revision.as_deref(),
                },
                execute,
                options.json,
            );
        }
        Command::Agent {
            command:
                Agent::Serve {
                    workspace,
                    socket,
                    duration,
                    kitsune_socket,
                    source,
                    json,
                },
        } => {
            let request = coven::agent_management::ServeRequest {
                workspace,
                socket,
                duration: duration
                    .try_into()
                    .map_err(|_| coven::Error::invalid_cli_arguments())?,
            };
            return match (kitsune_socket, source) {
                (Some(socket), Some(source)) => {
                    coven::agent_management_presentation::serve_arguments(
                        &request,
                        &coven::agent_management_presentation::PresentationRequest {
                            socket,
                            source,
                        },
                        json,
                    )
                }
                (None, None) => coven::agent_management::serve_arguments(&request, json),
                _ => Err(coven::Error::invalid_cli_arguments()),
            };
        }
        Command::Agent {
            command:
                Agent::Report {
                    endpoint,
                    provider,
                    event,
                    json,
                },
        } => {
            return coven::agent_management::report_arguments(
                &coven::agent_management::ReportRequest {
                    socket: endpoint.resolve()?,
                    provider,
                    event,
                },
                json,
            );
        }
        Command::Agent {
            command: Agent::Inventory { socket, json },
        } => {
            return coven::agent_management::inventory_arguments(
                &coven::agent_management::InventoryRequest { socket },
                json,
            );
        }
        Command::Agent {
            command: Agent::Discover { options },
        } => {
            let request = coven::agent_discovery::Request {
                socket: options.socket,
                pane: options.pane,
                expected_terminal: options.expected_terminal,
                timeout: options.timeout,
                max_response_bytes: options
                    .max_response_bytes
                    .try_into()
                    .map_err(|_| coven::Error::invalid_cli_arguments())?,
            };
            return if options.watch {
                coven::agent_discovery_watch::arguments(
                    &coven::agent_discovery_watch::WatchRequest {
                        discovery: request,
                        duration: options.duration.unwrap_or(60.0),
                        interval: options.interval.unwrap_or(2.0),
                        source: options.source,
                    },
                    options.json,
                )
            } else {
                coven::agent_discovery::arguments(&request, options.json)
            };
        }
        Command::Agent {
            command:
                Agent::ReportExtension {
                    endpoint,
                    provider,
                    event,
                    json,
                },
        } => {
            return coven::agent_management::extension_report_arguments(
                &coven::agent_management::ReportRequest {
                    socket: endpoint.resolve()?,
                    provider,
                    event: Some(event),
                },
                json,
            );
        }
        Command::Agent {
            command: Agent::NativeExtensions { command },
        } => {
            use coven::native_extensions::Operation;
            let (operation, options) = match command {
                AgentExtensions::Plan(o) => (Operation::Plan, o),
                AgentExtensions::Install(o) => (Operation::Install, o),
                AgentExtensions::Uninstall(o) => (Operation::Uninstall, o),
                AgentExtensions::Rollback(o) => (Operation::Rollback, o),
            };
            if options.socket.is_none() && !options.from_kitsune {
                return Err(coven::Error::invalid_cli_arguments());
            }
            let installing = matches!(operation, Operation::Plan | Operation::Install);
            let executable = if installing && options.executable.is_none() {
                Some(
                    std::env::current_exe()?
                        .into_os_string()
                        .into_string()
                        .map_err(|_| coven::Error::invalid_cli_arguments())?,
                )
            } else {
                options.executable
            };
            let request = coven::native_extensions::Request {
                extension_root: options.extension_root,
                executable,
                socket: installer_endpoint(
                    options.socket,
                    options.from_kitsune,
                    options.state_root,
                )?,
                migrate_kitsune: options.migrate_kitsune,
                apply: options.apply,
                operation,
            };
            return coven::native_extensions::arguments(&options.provider, &request, options.json);
        }
        Command::Agent {
            command: Agent::Extensions { command },
        } => {
            use coven::pi_extension::Operation;
            let (operation, options) = match command {
                AgentExtensions::Plan(o) => (Operation::Plan, o),
                AgentExtensions::Install(o) => (Operation::Install, o),
                AgentExtensions::Uninstall(o) => (Operation::Uninstall, o),
                AgentExtensions::Rollback(o) => (Operation::Rollback, o),
            };
            let request = coven::pi_extension::Request {
                extension_root: options.extension_root,
                executable: installer_executable(
                    options.executable,
                    options.from_kitsune,
                    matches!(operation, Operation::Plan | Operation::Install),
                )?,
                socket: installer_endpoint(
                    options.socket,
                    options.from_kitsune,
                    options.state_root,
                )?,
                migrate_kitsune: options.migrate_kitsune,
                apply: options.apply,
                operation,
            };
            return match options.provider.as_str() {
                "pi" => coven::pi_extension::arguments(&request, options.json),
                "opencode" => coven::opencode_extension::arguments(&request, options.json),
                _ => Err(coven::Error::invalid_cli_arguments()),
            };
        }
        Command::Agent {
            command: Agent::Hooks { command },
        } => {
            let (operation, options) = match command {
                AgentHooks::Plan(options) => (coven::claude_hooks::Operation::Plan, options),
                AgentHooks::Install(options) => (coven::claude_hooks::Operation::Install, options),
                AgentHooks::Uninstall(options) => {
                    (coven::claude_hooks::Operation::Uninstall, options)
                }
                AgentHooks::Rollback(options) => {
                    (coven::claude_hooks::Operation::Rollback, options)
                }
            };
            let executable = installer_executable(
                options.executable,
                options.from_kitsune,
                matches!(
                    operation,
                    coven::claude_hooks::Operation::Plan | coven::claude_hooks::Operation::Install
                ),
            )?;
            let socket =
                installer_endpoint(options.socket, options.from_kitsune, options.state_root)?;
            if options.provider == "codex" {
                return coven::codex_hooks::arguments(
                    &coven::codex_hooks::Request {
                        config_root: options.config_root,
                        executable,
                        socket,
                        migrate_kitsune: options.migrate_kitsune,
                        apply: options.apply,
                        operation,
                    },
                    options.json,
                );
            }
            let request = coven::claude_hooks::Request {
                config_root: options.config_root,
                executable,
                socket,
                migrate_kitsune: options.migrate_kitsune,
                apply: options.apply,
                operation,
            };
            return match options.provider.as_str() {
                "claude" => coven::claude_hooks::arguments(&request, options.json),
                "copilot" => coven::copilot_hooks::arguments(&request, options.json),
                _ => Err(coven::Error::invalid_cli_arguments()),
            };
        }
        Command::Agent { command } if !matches!(command, Agent::Send { .. }) => {
            let (items, action) = match command {
                Agent::Status { items } => (items, None),
                Agent::Start { items } => (items, Some(runtime::AgentAction::Start)),
                Agent::Stop { items } => (items, Some(runtime::AgentAction::Stop)),
                Agent::Restart { items } => (items, Some(runtime::AgentAction::Restart)),
                _ => unreachable!("new management routes handled above"),
            };
            let (workspace, items) = workspace::split_optional_workspace(&items)?;
            if action.is_some() && items.is_empty() {
                return Err(coven::Error::invalid_cli_arguments());
            }
            let ids = operand_strings(items)?;
            let result = match action {
                Some(action) => runtime::agent_change(&workspace, &ids, action),
                None => runtime::agent_status(&workspace, &ids),
            }?;
            return Ok(command_output(result.body, result.exit_code));
        }
        Command::Action { command } if !matches!(command, Action::Inspect { .. }) => {
            let result = match command {
                Action::EnableRuntimeLaunch { workspace, json } => {
                    actions::mutation::enable(&workspace, json)
                }
                Action::PrepareRuntimeLaunch { workspace, json } => {
                    actions::mutation::prepare(&workspace, json)
                }
                Action::Submit {
                    selector,
                    expect_manifest,
                    expect_checkpoint,
                    expect_decision,
                    json,
                } => {
                    let (workspace, id) =
                        action_arguments(selector.workspace_or_action, selector.action_id)?;
                    actions::mutation::submit(
                        &workspace,
                        &id,
                        &expect_manifest,
                        &expect_checkpoint,
                        &expect_decision,
                        json,
                    )
                }
                Action::AcknowledgeUnknown {
                    selector,
                    expect_claim,
                    json,
                } => {
                    let (workspace, id) =
                        action_arguments(selector.workspace_or_action, selector.action_id)?;
                    actions::mutation::acknowledge(&workspace, &id, &expect_claim, json)
                }
                Action::Stop { selector, json } => {
                    let (workspace, id) =
                        action_arguments(selector.workspace_or_action, selector.action_id)?;
                    actions::mutation::stop(&workspace, &id, json)
                }
                Action::Inspect { .. } => unreachable!("inspection is handled separately"),
            }?;
            return Ok(command_output(result.body, result.exit_code));
        }
        Command::Approve {
            items,
            agent,
            message,
            expect_revision,
            json,
        } => {
            let (workspace, items) = workspace::split_optional_workspace(&items)?;
            let checkpoint = items
                .first()
                .map(|item| operand_text(item))
                .transpose()?
                .unwrap_or("plan-approval");
            let result = checkpoint_decisions::decide(
                &workspace,
                checkpoint_decisions::DecisionRequest {
                    checkpoint: checkpoint.to_owned(),
                    action: checkpoint_decisions::DecisionAction::Approve,
                    notes: message.last().cloned().unwrap_or_default(),
                    source: "cli".into(),
                    agent: agent.last().cloned().unwrap_or_else(|| "all".into()),
                    expected_revision: expect_revision.last().cloned(),
                },
                !json.is_empty(),
            )?;
            return Ok(command_output(result.body, result.exit_code));
        }
        Command::Suggest {
            items,
            agent,
            expect_revision,
            json,
        } => {
            let (workspace, items) = workspace::split_optional_workspace(&items)?;
            if items.len() < 2 {
                return Err(coven::Error::invalid_cli_arguments());
            }
            let result = checkpoint_decisions::decide(
                &workspace,
                checkpoint_decisions::DecisionRequest {
                    checkpoint: operand_text(&items[0])?.to_owned(),
                    action: checkpoint_decisions::DecisionAction::Suggest,
                    notes: operand_strings(&items[1..])?.join(" "),
                    source: "cli".into(),
                    agent: agent.last().cloned().unwrap_or_else(|| "all".into()),
                    expected_revision: expect_revision.last().cloned(),
                },
                !json.is_empty(),
            )?;
            return Ok(command_output(result.body, result.exit_code));
        }
        Command::Review {
            items,
            agent,
            message,
        } => {
            let (workspace, items) = workspace::split_optional_workspace(&items)?;
            let code = checkpoint_decisions::review(
                &workspace,
                &operand_strings(items)?,
                agent.last().map(String::as_str).unwrap_or("all"),
                message.last().map(String::as_str).unwrap_or(""),
            )?;
            // Review owns interactive stdout; do not synthesize a report or LF.
            return Ok(command_output(String::new(), code));
        }
        Command::Send { items }
        | Command::Agent {
            command: Agent::Send { items },
        } => {
            let (workspace, items) = workspace::split_optional_workspace(&items)?;
            if items.len() < 2 {
                return Err(coven::Error::invalid_cli_arguments());
            }
            let result = runtime::send(
                &workspace,
                operand_text(&items[0])?,
                &operand_strings(&items[1..])?.join(" "),
            )?;
            return Ok(command_output(result.body, result.exit_code));
        }
        Command::Down { workspace } => {
            let result = runtime::down(&workspace)?;
            return Ok(command_output(result.body, result.exit_code));
        }
        Command::Agent { .. } => unreachable!("agent commands are handled above"),
        Command::Repository { command } => {
            return match command {
                Repository::Inspect {
                    workspace,
                    verify,
                    json,
                } => repositories::inspect_arguments(&workspace, verify, json),
                Repository::Register {
                    workspace,
                    path,
                    base,
                    delivery_target,
                    expect_repository_revision,
                    json,
                } => repositories::register_arguments(
                    &workspace,
                    &path,
                    &base,
                    &delivery_target,
                    &expect_repository_revision,
                    json,
                ),
            };
        }
        Command::Worker {
            command:
                Worker::Readiness {
                    workspace,
                    adapter,
                    profile,
                    executable,
                    timeout,
                    max_output_bytes,
                    json,
                },
        } => {
            return workers::readiness_arguments(
                &workspace,
                workers::ReadinessOptions {
                    adapter: &adapter,
                    profile: &profile,
                    executable: executable.as_deref(),
                    timeout,
                    max_output_bytes,
                    json,
                },
            );
        }
        Command::Observe {
            command:
                Observe::Djinn {
                    executable,
                    folder,
                    timeout,
                    max_output_bytes,
                    json,
                },
        } => {
            return djinn_observation::arguments(
                &executable,
                &folder,
                timeout,
                max_output_bytes,
                json,
            );
        }
        Command::Execution {
            command: Execution::Enable { workspace, options },
        } => return execution::enable_arguments(&workspace, options.borrowed(&[])),
        Command::Execution {
            command: Execution::Upgrade { workspace, options },
        } => return execution::upgrade_arguments(&workspace, options.borrowed(&[])),
        Command::Execution {
            command:
                Execution::Enroll {
                    items,
                    expect_tasks_revision,
                    rebind_source,
                    options,
                },
        } => {
            return execution::enroll_arguments(
                &items,
                !rebind_source.is_empty(),
                options.borrowed(&expect_tasks_revision),
            );
        }
        Command::Execution {
            command:
                Execution::Recover {
                    workspace,
                    confirm_authority,
                    archive_pending: _,
                    expect_execution_revision,
                    json,
                },
        } => {
            return execution::recover_arguments(
                &workspace,
                if confirm_authority {
                    execution::ExecutionRecoveryMode::ConfirmAuthority
                } else {
                    execution::ExecutionRecoveryMode::ArchivePending
                },
                expect_execution_revision.last().map(String::as_str),
                !json.is_empty(),
            );
        }
        Command::Execution {
            command: Execution::Inspect { workspace, json },
        } => {
            return execution::inspect_arguments(&workspace, !json.is_empty());
        }
        Command::Task {
            command: Task::Attempt { command },
        } => {
            return match command {
                Attempt::Prepare {
                    items,
                    intent,
                    graph_revision,
                    expect_tasks_revision,
                    options,
                } => {
                    let input = match intent.last() {
                        Some(path) => execution::PreparationInput::Intent(path),
                        None => execution::PreparationInput::GraphRevision(
                            graph_revision.last().map(String::as_str).unwrap_or(""),
                        ),
                    };
                    execution::prepare_arguments(
                        &items,
                        input,
                        options.borrowed(&expect_tasks_revision),
                    )
                }
                Attempt::Cancel {
                    items,
                    reason,
                    expect_execution_revision,
                    request_id,
                    json,
                } => execution::cancel_arguments(
                    &items,
                    reason.last().map(String::as_str).unwrap_or(""),
                    expect_execution_revision
                        .last()
                        .map(String::as_str)
                        .unwrap_or(""),
                    request_id.last().map(String::as_str).unwrap_or(""),
                    !json.is_empty(),
                ),
                Attempt::List {
                    workspace,
                    task,
                    json,
                } => execution::attempt_list_arguments(
                    &workspace,
                    task.last().map(String::as_str),
                    !json.is_empty(),
                ),
                Attempt::Inspect { items, json } => {
                    execution::attempt_inspect_arguments(&items, !json.is_empty())
                }
            };
        }
        Command::Task {
            command: Task::Graph { command },
        } => {
            return match command {
                Graph::Propose {
                    workspace,
                    document,
                    expect_tasks_revision,
                    options,
                } => {
                    let path = document
                        .last()
                        .map(PathBuf::as_path)
                        .unwrap_or(std::path::Path::new(""));
                    execution::propose_arguments(
                        &workspace,
                        path,
                        options.borrowed(&expect_tasks_revision),
                    )
                }
                Graph::Decide {
                    items,
                    decision,
                    reason,
                    expect_graph_digest,
                    expect_tasks_revision,
                    options,
                } => execution::decide_arguments(
                    &items,
                    decision.last().map(String::as_str).unwrap_or(""),
                    reason.last().map(String::as_str).unwrap_or(""),
                    expect_graph_digest.last().map(String::as_str).unwrap_or(""),
                    options.borrowed(&expect_tasks_revision),
                ),
                Graph::Inspect { items, json } => {
                    execution::graph_inspect_arguments(&items, !json.is_empty())
                }
                Graph::Export { items, json } => {
                    execution::graph_export_arguments(&items, !json.is_empty())
                }
            };
        }
        Command::Next { workspace } => return checkpoint_guidance::next_arguments(&workspace),
        Command::Goal { items } => return workspace_commands::goal_arguments(&items),
        Command::Message { items } => return workspace_commands::message_arguments(&items),
        Command::Messages {
            workspace,
            raw,
            pretty: _,
        } => {
            return workspace_commands::history_arguments(
                &workspace,
                workspace_commands::HistoryKind::Messages,
                raw,
            );
        }
        Command::Events {
            workspace,
            raw,
            pretty: _,
        } => {
            return workspace_commands::history_arguments(
                &workspace,
                workspace_commands::HistoryKind::Events,
                raw,
            );
        }
        Command::Status { workspace } => return workspace_commands::status_arguments(&workspace),
        Command::Init {
            workspace,
            name,
            agents,
            opencode_command,
            multiplexer,
            example,
            blank,
            force,
        } => {
            return init::arguments(
                &workspace,
                &init::Options {
                    name,
                    agents,
                    opencode_command,
                    multiplexer,
                    example,
                    blank,
                    force,
                },
            );
        }
        Command::Refresh { workspace } => return refresh::arguments(&workspace),
        Command::State {
            command:
                State::ImportTasks {
                    workspace,
                    expect_revision,
                    json,
                },
        } => {
            return state_commands::import_arguments(&workspace, &expect_revision, json);
        }
        Command::State {
            command:
                State::RecoverTasks {
                    workspace,
                    repair_projection,
                    resume_import,
                    abort_import: _,
                    expect_revision,
                    json,
                },
        } => {
            let mode = if repair_projection {
                state_commands::RecoveryMode::RepairProjection
            } else if resume_import {
                state_commands::RecoveryMode::ResumeImport
            } else {
                state_commands::RecoveryMode::AbortImport
            };
            return state_commands::recover_arguments(
                &workspace,
                mode,
                expect_revision.as_deref(),
                json,
            );
        }
        Command::Task {
            command:
                Task::Add {
                    items,
                    owner,
                    notes,
                    expect_revision,
                    request_id,
                    json,
                },
        } => {
            let result = task_mutation::add_arguments(
                &items,
                owner.last().map(String::as_str),
                notes.last().map(String::as_str).unwrap_or(""),
                expect_revision.last().map(String::as_str),
                request_id.last().map(String::as_str),
            )?;
            return task_mutation::render_result(&result, !json.is_empty(), "add");
        }
        Command::Task {
            command:
                Task::Assign {
                    items,
                    expect_revision,
                    request_id,
                    json,
                },
        } => {
            let result = task_mutation::assign_arguments(
                &items,
                expect_revision.last().map(String::as_str),
                request_id.last().map(String::as_str),
            )?;
            return task_mutation::render_result(&result, !json.is_empty(), "assign");
        }
        Command::Checkpoint {
            command: Checkpoint::Inspect { items, json },
        } => checkpoint_workspace::inspect_text_arguments(&items, !json.is_empty()),
        Command::Action {
            command:
                Action::Inspect {
                    workspace_or_action,
                    action_id,
                    json,
                },
        } => {
            let (workspace, action_id) = action_arguments(workspace_or_action, action_id)?;
            if json {
                actions::inspect_json_argument(&workspace, &action_id)
            } else {
                actions::inspect_cli_pretty(&workspace, &action_id)
            }
        }
        Command::Action { .. } => unreachable!("action mutations are handled above"),
        Command::Execution {
            command: Execution::History { workspace, json: _ },
        } => execution::history_json_argument(&workspace),
        Command::Handoff {
            command:
                Handoff::Collect {
                    workspace,
                    file,
                    expect_sha256,
                    expect_tasks_revision,
                    json,
                },
        } => {
            let report =
                collection::collect(&workspace, &file, &expect_sha256, &expect_tasks_revision)?;
            let code = collection_exit(report.delivery());
            return Ok(TaskOutput {
                stdout: archive::output(&report, json)?,
                warnings: Vec::new(),
                exit_code: code,
            });
        }
        Command::State {
            command: State::Inspect { workspace, json },
        } => return state_commands::inspect_arguments(&workspace, json),
        Command::Task {
            command: Task::List { workspace, json },
        } => tasks::list_argument(&workspace, json),
        Command::Handoff {
            command: Handoff::Validate { file, json },
        } => archive::output(&archive::validate_file(&file)?, json),
        Command::Handoff {
            command:
                Handoff::Inspect {
                    workspace,
                    collection_id,
                    json,
                },
        } => archive::output(&archive::inspect(&workspace, &collection_id)?, json),
        Command::Handoff {
            command:
                Handoff::List {
                    workspace,
                    task,
                    json,
                },
        } => archive::output(&archive::list(&workspace, task.as_deref())?, json),
    };
    Ok(TaskOutput {
        stdout: report?,
        warnings: Vec::new(),
        exit_code: 0,
    })
}

fn command_output(stdout: String, exit_code: u8) -> TaskOutput {
    TaskOutput {
        stdout,
        warnings: Vec::new(),
        exit_code,
    }
}

fn run_attempt(command: CheckoutAttemptCommand) -> Result<TaskOutput> {
    use coven::jobs::attempts;
    if let CheckoutAttemptCommand::Run {
        prompt_file,
        prompt,
        apply_checkout,
        ..
    } = &command
    {
        if !*apply_checkout || prompt_file.is_some() == prompt.is_some() {
            return Err(coven::Error::invalid_cli_arguments());
        }
    }
    let store_root = attempts::default_store_root()?;
    match command {
        CheckoutAttemptCommand::Plan {
            source,
            base_commit,
            branch,
            target,
            timeout_seconds,
        } => {
            let plan = attempts::plan(&attempts::PlanOptions {
                store_root,
                job_store_root: coven::jobs::default_store_root()?,
                source,
                base_commit,
                branch,
                target,
                timeout_seconds,
                ygg_executable: None,
            })?;
            Ok(command_output(serde_json::to_string_pretty(&plan)?, 0))
        }
        CheckoutAttemptCommand::Run {
            plan_file,
            apply_checkout,
            prompt_file,
            prompt,
            from_job,
            agent,
            timeout_seconds,
            max_output_bytes,
            dry_run,
            json,
        } => {
            let task = match (prompt_file, prompt) {
                (Some(path), None) => coven::jobs::TaskInput::File(path),
                (None, Some(text)) => coven::jobs::TaskInput::Inline(text),
                _ => return Err(coven::Error::invalid_cli_arguments()),
            };
            let requested_task = task.clone();
            let requested_source = from_job.clone();
            let options = attempts::RunOptions {
                store_root,
                job_store_root: coven::jobs::default_store_root()?,
                plan_file,
                task,
                from_job,
                agent,
                coven_executable: std::env::current_exe()?,
                ygg_executable: None,
                execute: !dry_run,
                apply_checkout,
                timeout_seconds,
                max_output_bytes,
            };
            let mut progress = coven::jobs::StderrProgress::new();
            let result = if json {
                attempts::run(&options)
            } else {
                attempts::run_with_progress(&options, &mut |event| progress.observe(event))
            };
            let report = match result {
                Ok(report) => report,
                Err(error) => {
                    let source_hint = requested_source
                        .as_deref()
                        .and_then(|id| job_source_failure(error.code(), id));
                    return match source_hint.or_else(|| job_task_failure(&error, &requested_task)) {
                        Some(output) => Ok(attempt_input_hint(output)),
                        None => Err(error),
                    };
                }
            };
            let mut stdout = if json {
                serde_json::to_string_pretty(&report.summary)?
            } else {
                attempts::render_human(&report)
            };
            if !json && progress.failed() {
                stdout
                    .push_str("\nNote: progress output unavailable; attempt outcome is unchanged.");
            }
            Ok(command_output(stdout, report.cli_exit_code))
        }
        CheckoutAttemptCommand::Show { attempt_id, json } => {
            let stdout = if json {
                serde_json::to_string_pretty(&attempts::show(&store_root, &attempt_id)?)?
            } else {
                attempts::render_human(&attempts::show_with_answer(&store_root, &attempt_id)?)
            };
            Ok(command_output(stdout, 0))
        }
        CheckoutAttemptCommand::Status { attempt_id, json } => {
            let view = attempts::status(&store_root, &attempt_id)?;
            let exit = job_inspection_exit(&view);
            let stdout = if json {
                serde_json::to_string_pretty(&view)?
            } else {
                attempts::render_status_human(&view)
            };
            Ok(command_output(stdout, exit))
        }
        CheckoutAttemptCommand::Cancel { attempt_id, json } => {
            let view = attempts::cancel(&store_root, &attempt_id)?;
            let exit = job_inspection_exit(&view);
            let stdout = if json {
                serde_json::to_string_pretty(&view)?
            } else {
                attempts::render_cancel_human(&view)
            };
            Ok(command_output(stdout, exit))
        }
        CheckoutAttemptCommand::Open { attempt_id } => Ok(command_output(
            String::new(),
            attempts::open(&store_root, &attempt_id)?,
        )),
    }
}

fn attempt_input_hint(mut output: TaskOutput) -> TaskOutput {
    for warning in &mut output.warnings {
        *warning = warning.replace("No agent was started and no job directory was created.",
            "This input diagnostic does not establish attempt/checkout effects. Preserve retained evidence and the target; do not automatically retry apply, remove the checkout, or reset files.");
    }
    output
}

fn attempt_failure(code: &str) -> Option<TaskOutput> {
    if !code.starts_with("attempt_")
        || !code
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
    {
        return None;
    }
    let cause = match code {
        "attempt_plan_invalid" => {
            "The saved attempt plan is invalid, incompatible, or no longer matches the required inputs. Generate and inspect a complete fresh plan before applying it."
        }
        "attempt_ygg_incompatible" => {
            "The selected Ygg interface is incompatible with this attempt workflow. Use a supported Ygg installation; no executable override is accepted by this CLI."
        }
        "attempt_already_exists" => {
            "This attempt/operation identity is already retained. Inspect it rather than repeating provisioning."
        }
        "attempt_task_too_large" => {
            "The complete assembled task, including saved context, exceeds the 8 KiB attempt/workflow limit. Use a smaller task or source; input is not truncated or summarized."
        }
        "attempt_provisioning_refused" => {
            "Ygg refused provisioning. Inspect the retained receipt and diagnostics; refusal alone is not a cleanup or checkout-absence guarantee."
        }
        "attempt_provisioning_unknown" => {
            "The apply receipt cannot establish the checkout outcome. A checkout may have been created or changed; preserve the target and all retained evidence."
        }
        "attempt_checkout_mismatch" => {
            "The observed checkout does not match the approved plan/base/branch/target. Do not reset or reuse it to force workflow execution."
        }
        "attempt_workflow_unqualified" => {
            "Provisioning may have succeeded, but the implementation/review workflow report did not qualify. Preserve checkout and job evidence for inspection."
        }
        _ => {
            "The attempt could not complete its planning, provisioning, checkout validation, or workflow checks."
        }
    };
    Some(TaskOutput {
        stdout: String::new(),
        exit_code: 1,
        warnings: vec![format!(
            "[ERROR] {code}: {cause} Normal configured Ygg attachments and applicable consent/hooks/filters are evaluated at apply time, not frozen per file by the plan. Source dirty changes are not copied as a change bundle: this workflow selects the committed base. Checkout or job-data effects may already exist, including after cancellation or a historical/unknown receipt. Do not automatically retry apply, remove the checkout, reset files, or break fences. Retain evidence and inspect attempt show/status before deciding what to do. A completed review is not task acceptance or verification."
        )],
    })
}

fn job_removal_failure(code: &str) -> Option<TaskOutput> {
    if !code.starts_with("job_remove_")
        || !code
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
    {
        return None;
    }
    let cause = match code {
        "job_remove_migration_reference" => {
            "Migration evidence is unsupported, incomplete or ambiguous. Completed consistent associations can qualify only with exact verified legacy alias entries; a migration reference alone is not deletion authority."
        }
        "job_remove_migration_alias_conflict"
        | "job_remove_migration_scope_changed"
        | "job_remove_migration_identity"
        | "job_remove_migration_identity_conflict" => {
            "A migration alias entry, target, parent or identity conflicts with the validated removal scope. Preserve the entry and evidence; do not unlink it just because a journal names its path."
        }
        "job_remove_migration_incomplete" => {
            "Migration evidence is incomplete or unsettled. Preserve legacy aliases, shared journals and recovery evidence rather than assuming migration completed."
        }
        "job_remove_migration_busy" => {
            "Migration/removal state is busy or cannot be safely coordinated. Preserve both locations and journals; do not bypass ownership or locking checks."
        }
        _ => "Job removal could not complete or establish safe eligibility.",
    };
    Some(TaskOutput {
        stdout: String::new(),
        exit_code: 1,
        warnings: vec![format!(
            "[ERROR] {code}: {cause} Inspect the selected store and any retained removal transaction/evidence. After a removal failure the ID may already be retired while artifacts remain; do not replace the directory or automatically roll back, purge, retry, or clean up the store. Only validated explicit resumption of the same known safe operation is supported; a refusal is not permission to bypass checks or proceed destructively. Active or unconfirmed owners/socket entries, unsettled/conflicting migration evidence, and incomplete/malformed scans are refused. Only verified known associated legacy alias entries may be unlinked alongside selected job data; aliases are never followed to delete their targets. Source-workspace files, legacy directories, unrelated aliases/jobs and shared journals are retained. Reappearing aliases after completion require review, not automatic unlink. Removal never cancels processes, follows stored PIDs, cascades to related jobs/attempts, or removes a checkout/worktree. Logical bytes are not guaranteed reclaimed disk space or secure erasure; retained audit journals may contain historical paths."
        )],
    })
}

fn job_inspection_exit(summary: &serde_json::Value) -> u8 {
    if summary["inspection"]["suggested_exit_code"].as_u64() == Some(0) {
        0
    } else {
        1
    }
}

fn job_source_failure(code: &str, requested_id: &str) -> Option<TaskOutput> {
    let explanation = match code {
        "job_context_source_id_invalid" => {
            "Use one saved job ID (job-...), not a file or directory path."
        }
        "job_context_source_job_missing" => {
            "The source job was not found in the selected central store. Check job list and the requested ID."
        }
        "job_context_source_job_unavailable" => {
            "The source job directory is unavailable or unsafe. Use an owned private job directory, not a symlink or alias."
        }
        "job_context_source_record_invalid" => {
            "The saved source result is missing, unsafe, too large, malformed, or inconsistent. Inspect that job's record before reusing its answer."
        }
        "job_context_source_not_terminal" => {
            "The source has no supported terminal result. Wait for its recorded result or choose another saved job; running or unknown state is not reusable input."
        }
        "job_context_source_inconsistent" => {
            "The saved answer metadata does not match an available captured answer. Inspect the source record and choose consistent saved data."
        }
        "job_context_source_answer_missing" => "The source has no retained answer.txt to copy.",
        "job_context_source_answer_type" => {
            "The source answer must be a regular file, not a directory, FIFO, or device."
        }
        "job_context_source_answer_read" => {
            "The source answer could not be safely opened or read. Symlinks are refused; check its file type and permissions."
        }
        "job_context_source_answer_not_private" => {
            "The source answer must be private and owned by the current user."
        }
        "job_context_source_answer_not_utf8" => {
            "The saved source answer must contain valid UTF-8 text."
        }
        "job_context_source_answer_empty" => {
            "The saved source answer is empty or blank. Choose a source with nonblank captured answer text."
        }
        "job_context_new_task_not_utf8" => "The new task must contain valid UTF-8 text.",
        "job_context_new_task_blank" => "The new task must contain nonblank text.",
        "job_context_prompt_too_large" => {
            "The complete assembled input (new task, saved answer, and framing) exceeds the 64 KiB leaf prompt budget. Use a smaller source or task; input is never silently truncated or summarized."
        }
        "job_managed_prompt_too_large" => {
            "The complete assembled task, including saved context, exceeds the 8 KiB managed-task limit (--workers 2). Use a single worker (--workers 1) or a smaller source; single-agent jobs accept up to 64 KiB of assembled input."
        }
        _ => return None,
    };
    // Encode all non-printable/non-ASCII UTF-16 units after JSON quoting, so even
    // invalid IDs containing terminal controls or bidi remain a safe JSON string.
    let quoted = serde_json::to_string(requested_id).ok()?;
    let requested: String = quoted
        .encode_utf16()
        .map(|unit| {
            if (0x20..=0x7e).contains(&unit) {
                char::from(unit as u8).to_string()
            } else {
                format!("\\u{unit:04x}")
            }
        })
        .collect();
    Some(TaskOutput {
        stdout: String::new(),
        warnings: vec![format!(
            "[ERROR] {code}: {explanation} Requested --from: {requested}. The --from source supplies copied untrusted data for a fresh job; it does not select a resumed session or execution parent. No agent was started and no job directory was created."
        )],
        exit_code: 1,
    })
}

fn job_implement_review_failure(code: &str, workflow: Option<JobWorkflow>) -> Option<TaskOutput> {
    if !(code.starts_with("job_review_") || code.starts_with("job_implement_review_"))
        || !code
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
    {
        return None;
    }
    // This family can include post-allocation capture/consistency failures.
    // Do not claim no job/agent was created or repeat error/provider bodies.
    let review_only = matches!(workflow, Some(JobWorkflow::Review));
    let cause = match code {
        "job_review_no_workspace_changes" if review_only => {
            "There are no supported existing workspace changes to review. Review-only requires captured staged, unstaged, or nonignored untracked changes; use implement-review when implementation is needed first."
        }
        "job_review_no_workspace_changes" => {
            "No supported workspace changes were captured for review. Inspect the implementation outcome and retained artifacts; the coordinator will not invent changes or retry automatically."
        }
        "job_review_workspace_not_clean" if review_only => {
            "The workspace did not satisfy the selected capture state. Review-only expects existing dirty changes; inspect the repository and captured-change diagnostics rather than treating this as a clean-start requirement."
        }
        "job_review_workspace_not_clean" => {
            "The workspace is not clean: staged, unstaged, or nonignored untracked changes are present. Inspect that work before starting another implementation/review run."
        }
        "job_review_requires_git_toplevel" => {
            "The selected workspace must be the Git repository's toplevel, not a subdirectory or a non-Git directory, with an existing HEAD."
        }
        "job_review_store_inside_repository" => {
            "The selected job store is inside the repository. Use a job-store namespace outside the selected workspace."
        }
        "job_review_git_not_found" => {
            "A regular executable Git command could not be found on PATH."
        }
        "job_review_head_invalid" => {
            "An existing valid Git HEAD is required; unborn or invalid HEAD metadata is unsupported."
        }
        "job_review_git_filters_unsupported" => {
            "Configured Git filters are unsupported for this captured-change workflow."
        }
        "job_review_sparse_checkout_unsupported" => {
            "Sparse checkouts are unsupported for this workflow."
        }
        "job_review_index_unsupported" => {
            "The Git index contains unsupported state, such as unmerged entries or submodules."
        }
        "job_review_repository_changed" | "job_review_repository_redirected" => {
            "HEAD or repository identity changed or was redirected. A stable repository baseline could not be established or preserved."
        }
        "job_review_changed_paths_limit" => "The captured changes exceed the 32-path limit.",
        "job_review_changes_over_budget" | "job_review_file_aggregate_limit" => {
            "The complete captured change bundle, including its manifest, exceeds the 24 KiB budget."
        }
        "job_review_prompt_input_over_budget" | "job_review_generated_prompt_too_large" => {
            "The task/report/change inputs or generated reviewer prompt exceed their workflow byte budgets; input is not silently truncated or summarized."
        }
        "job_review_binary_or_non_utf8" => {
            "Binary or non-UTF-8 changes cannot be included in this text change bundle."
        }
        "job_review_nonignored_special_file" => {
            "The workspace-wide audit found a nonignored special file, such as a FIFO, socket, or device. Git change listings can omit these unsupported entries. Inspect the workspace and choose a supported workspace/capture; do not automatically remove special files or reset user work. Ignored content is not reviewed."
        }
        "job_review_tree_scan_limit" | "job_review_tree_scan_budget_insufficient" => {
            "The bounded workspace-wide audit cannot complete within its entry, depth, path-length, or aggregate-pathname limit: a limit was reached or mandatory remaining captures cannot fit the current audit budget. Use a smaller supported workspace/capture after inspecting its contents; budget refusal is not proof that omitted entries are safe. Ignored content is not reviewed."
        }
        "job_review_ignore_query_limit" | "job_review_ignore_query_budget_insufficient" => {
            "The workspace-wide audit cannot complete within its bounded Git ignore-classification queries (maximum 256): the query limit was reached or mandatory remaining captures cannot fit the current query budget. Reduce the supported workspace/capture complexity after inspecting it; unclassified entries are not accepted by omission. Ignored content is not reviewed."
        }
        "job_review_nested_repository_unsupported" => {
            "The workspace audit found an unsupported nested repository boundary. Inspect that boundary and choose a supported toplevel workspace/capture; do not automatically remove repositories or Git metadata, or reset user work. Ignored content is not reviewed."
        }
        "job_review_path_not_utf8" => {
            "A workspace path cannot be represented as supported UTF-8 metadata. Inspect the unsupported path and choose a supported workspace/capture. Ignored content is not reviewed."
        }
        "job_review_capture_unstable"
        | "job_review_workspace_changed_during_review"
        | "job_review_pre_dispatch_changes" => {
            "Workspace contents changed during capture, dispatch preparation, or review. The captured evidence cannot be treated as stable."
        }
        "job_review_path_unsafe"
        | "job_review_path_unavailable_or_unsafe"
        | "job_review_file_type_or_size" => {
            "A workspace/captured path is unsafe, unavailable, not a supported regular file, or over the file-size budget. Inspect the unsupported workspace content; ignored content is not reviewed."
        }
        "job_review_capture_stopped" => {
            "Change capture was stopped by cancellation or the workflow deadline."
        }
        _ => {
            "The review workflow could not complete its repository, input, or captured-change checks."
        }
    };
    let requirements = if review_only {
        "Review-only requires existing dirty changes at the canonical Git toplevel with an existing HEAD, supported nonsparse/non-unmerged index state without submodules or filters, and a job store outside the repository. It does not run an implementer or require a clean starting workspace."
    } else {
        "Implementation/review requires a clean Git toplevel with an existing HEAD, no nonignored untracked dirt, no sparse/unmerged/submodule state, and a job store outside the repository."
    };
    Some(TaskOutput {
        stdout: String::new(),
        warnings: vec![format!(
            "[ERROR] {code}: {cause} {requirements} The assembled task limit is 8 KiB; reports and the complete change bundle including manifest are limited to 24 KiB, with at most 32 changed paths. No automatic fixes, retries, commits, merge or push are performed by the coordinator. Workspace or job-data writes may already have occurred; inspect the workspace and retain any prepared job artifacts."
        )],
        exit_code: 1,
    })
}

fn job_task_failure(error: &coven::Error, task: &coven::jobs::TaskInput) -> Option<TaskOutput> {
    match task {
        coven::jobs::TaskInput::File(path) => job_prompt_failure(error, path),
        coven::jobs::TaskInput::Inline(_) => job_inline_failure(error.code()),
    }
}

fn job_inline_failure(code: &str) -> Option<TaskOutput> {
    let explanation = match code {
        "job_prompt_blank" => "The inline task must contain nonblank text.",
        "job_inline_prompt_too_large" => {
            "The inline task exceeds the 64 KiB UTF-8 byte limit. Use a shorter task; input is not truncated or summarized."
        }
        "job_managed_prompt_too_large" => {
            "The complete assembled task, including saved context, exceeds the 8 KiB managed-task limit (--workers 2). Use a single worker (--workers 1) or a smaller task/source; single-agent jobs accept up to 64 KiB of assembled input."
        }
        _ => return None,
    };
    Some(TaskOutput {
        stdout: String::new(),
        warnings: vec![format!(
            "[ERROR] {code}: {explanation} No agent was started and no job directory was created."
        )],
        exit_code: 1,
    })
}

fn job_prompt_failure(error: &coven::Error, path: &std::path::Path) -> Option<TaskOutput> {
    let explanation = match error.code() {
        "job_prompt_file_not_found" => "The prompt file or a parent directory was not found.",
        "job_prompt_file_permission_denied" => {
            "Permission was denied while accessing the prompt file; check file and parent-directory permissions."
        }
        "job_prompt_file_symlink_not_allowed" => {
            "The prompt path is a final symlink or encounters a symlink loop; use a regular file without a final symlink."
        }
        "job_prompt_file_not_regular" => {
            "The prompt file must be a regular file, not a directory, FIFO, or device."
        }
        "job_prompt_file_too_large" => "The prompt file exceeds the 64 KiB limit.",
        "job_managed_prompt_too_large" => {
            "The complete assembled task, including saved context, exceeds the 8 KiB managed-task limit (--workers 2). Use a single worker (--workers 1) or a smaller source; single-agent jobs accept up to 64 KiB of assembled input."
        }
        "job_prompt_file_unavailable" => {
            "The prompt file could not be opened or read; check its path, type, and accessibility."
        }
        "job_prompt_not_utf8" => "The prompt file must contain valid UTF-8 text.",
        "job_prompt_blank" => "The prompt file must contain nonblank text.",
        _ => return None,
    };
    // JSON strings keep untrusted path controls out of the terminal output.
    let requested = serde_json::to_string(&path.to_string_lossy()).ok()?;
    let resolved = if path.is_absolute() {
        Some(path.to_path_buf())
    } else {
        std::env::current_dir().ok().map(|cwd| cwd.join(path))
    };
    let resolved = resolved
        .and_then(|path| serde_json::to_string(&path.to_string_lossy()).ok())
        .map(|path| format!(" Resolved absolute path: {path}."))
        .unwrap_or_default();
    Some(TaskOutput {
        stdout: String::new(),
        warnings: vec![format!(
            "[ERROR] {}: {explanation} Requested --prompt-file: {requested}.{resolved} Prompt files must exist before running. Relative --prompt-file paths are resolved against the current working directory, not the selected workspace. Pass an explicit path to the intended file. No agent was started and no job directory was created.",
            error.code()
        )],
        exit_code: 1,
    })
}

fn lead_operation(items: &[PathBuf], clear: bool) -> Result<lead::Operation> {
    if clear {
        return Ok(lead::Operation::Clear);
    }
    let Some(first) = items.first() else {
        return Ok(lead::Operation::Show);
    };
    Ok(match operand_text(first)? {
        "status" | "show" => lead::Operation::Show,
        "clear" | "remove" | "unset" => lead::Operation::Clear,
        "set" if items.len() > 1 => lead::Operation::Set(operand_text(&items[1])?.to_owned()),
        agent => lead::Operation::Set(agent.to_owned()),
    })
}

fn operand_text(item: &std::path::Path) -> Result<&str> {
    item.to_str().ok_or_else(coven::Error::non_unicode_operand)
}

fn operand_strings(items: &[PathBuf]) -> Result<Vec<String>> {
    items
        .iter()
        .map(|item| operand_text(item).map(str::to_owned))
        .collect()
}

fn action_arguments(first: PathBuf, action_id: Option<String>) -> Result<(PathBuf, String)> {
    match action_id {
        Some(id) => Ok((first, id)),
        None => Ok((
            PathBuf::from("."),
            std::str::from_utf8(first.as_os_str().as_encoded_bytes())?.to_owned(),
        )),
    }
}

fn main() -> std::process::ExitCode {
    if let Some(code) = coven::process_supervisor_entry() {
        return std::process::ExitCode::from(code);
    }
    let arguments: Vec<_> = std::env::args_os().collect();
    let has_terminator = arguments.iter().any(|argument| argument == "--");
    let (command, parse_arguments) = cli_operands::checkpoint_compat(&arguments);
    let matches = command.get_matches_from(&parse_arguments);
    validate_checkpoint_option_order(&matches, has_terminator).unwrap_or_else(|error| error.exit());
    validate_execution_option_order(&matches, has_terminator).unwrap_or_else(|error| error.exit());
    validate_task_option_order(&matches, &arguments).unwrap_or_else(|error| error.exit());
    validate_runtime_option_order(&matches, &arguments).unwrap_or_else(|error| error.exit());
    if (matches.subcommand_matches("init").is_some()
        || matches.subcommand_matches("state").is_some()
        || matches.subcommand_matches("refresh").is_some()
        || matches.subcommand_matches("goal").is_some()
        || matches.subcommand_matches("message").is_some()
        || matches.subcommand_matches("messages").is_some()
        || matches.subcommand_matches("events").is_some()
        || matches.subcommand_matches("status").is_some()
        || matches.subcommand_matches("next").is_some()
        || matches.subcommand_matches("checkpoint").is_some())
        && non_operand_number(&arguments)
    {
        Cli::command()
            .error(
                clap::error::ErrorKind::UnknownArgument,
                "option-like literal values require -- or option=value syntax",
            )
            .exit();
    }
    let cli = Cli::from_arg_matches(&matches).unwrap_or_else(|error| error.exit());
    // File/history commands supply complete literal output, including its LF
    // policy. Existing report commands retain their single added terminal LF.
    let literal = matches!(
        &cli.command,
        Command::Goal { .. }
            | Command::Message { .. }
            | Command::Messages { .. }
            | Command::Events { .. }
            | Command::Status { .. }
            | Command::Next { .. }
    );
    match run(cli) {
        Ok(output) => {
            if write_stdout(&mut std::io::stdout().lock(), &output.stdout, literal).is_err() {
                return std::process::ExitCode::FAILURE;
            }
            for warning in output.warnings {
                if writeln!(std::io::stderr().lock(), "{warning}").is_err() {
                    return std::process::ExitCode::FAILURE;
                }
            }
            std::process::ExitCode::from(output.exit_code)
        }
        Err(error) => {
            let _ = writeln!(std::io::stderr().lock(), "[ERROR] {error}");
            std::process::ExitCode::FAILURE
        }
    }
}

fn write_stdout(writer: &mut impl Write, text: &str, literal: bool) -> std::io::Result<()> {
    if text.is_empty() {
        return Ok(());
    }
    writer.write_all(text.as_bytes())?;
    if !literal {
        writer.write_all(b"\n")?;
    }
    // Literal output may have no LF, so a buffered stdout error can otherwise
    // appear only during process cleanup and incorrectly leave a zero exit code.
    writer.flush()
}

// Python's nargs="*" wrapper accepts the flag before or after the operand group,
// but not between operands or before a trailing terminator after operands. Clap
// drops terminators, so retain their presence; parsed indices supply all ordering.
// Semantic operand count and workspace selection still happen after preflight.
fn validate_checkpoint_option_order(
    matches: &clap::ArgMatches,
    has_terminator: bool,
) -> std::result::Result<(), clap::Error> {
    let Some(inspect) = matches
        .subcommand_matches("checkpoint")
        .and_then(|command| command.subcommand_matches("inspect"))
    else {
        return Ok(());
    };
    validate_json_operand_group(inspect, has_terminator)
}

fn validate_runtime_option_order(
    matches: &clap::ArgMatches,
    arguments: &[std::ffi::OsString],
) -> std::result::Result<(), clap::Error> {
    let Some((name, command)) = matches.subcommand() else {
        return Ok(());
    };
    let flags: &[&str] = match name {
        "approve" => &["agent", "message", "expect_revision", "json"],
        "suggest" => &["agent", "expect_revision", "json"],
        "review" => &["agent", "message"],
        "lead" => &["clear", "message"],
        "send" | "agent" | "down" | "action" | "standup" | "console" | "bootstrap" | "plan"
        | "up" | "restart" => &[],
        _ => return Ok(()),
    };
    if non_operand_number(arguments) {
        return Err(Cli::command().error(
            clap::error::ErrorKind::UnknownArgument,
            "option-like literal values require -- or option=value syntax",
        ));
    }
    // argparse's optional workspace cannot resume at a terminator after a flag.
    if name == "up"
        && arguments.iter().any(|arg| arg == "--")
        && command.value_source("workspace") == Some(clap::parser::ValueSource::CommandLine)
        && command.index_of("workspace").is_some_and(|workspace| {
            command.indices_of("replace").is_some_and(|mut flags| {
                *command.get_one::<bool>("replace").unwrap_or(&false)
                    && flags.any(|flag| flag > workspace)
            })
        })
    {
        return Err(Cli::command().error(
            clap::error::ErrorKind::UnknownArgument,
            "options after the workspace cannot precede a trailing terminator",
        ));
    }
    if !flags.is_empty() {
        validate_flag_operand_group(command, arguments.iter().any(|arg| arg == "--"), flags)?;
    }
    Ok(())
}

fn validate_execution_option_order(
    matches: &clap::ArgMatches,
    has_terminator: bool,
) -> std::result::Result<(), clap::Error> {
    if let Some(enroll) = matches
        .subcommand_matches("execution")
        .and_then(|execution| execution.subcommand_matches("enroll"))
    {
        return validate_flag_operand_group(
            enroll,
            has_terminator,
            &[
                "expect_execution_revision",
                "expect_tasks_revision",
                "request_id",
                "json",
                "rebind_source",
            ],
        );
    }
    let Some(task) = matches.subcommand_matches("task") else {
        return Ok(());
    };
    if let Some(prepare) = task
        .subcommand_matches("attempt")
        .and_then(|attempt| attempt.subcommand_matches("prepare"))
    {
        return validate_flag_operand_group(
            prepare,
            has_terminator,
            &[
                "intent",
                "graph_revision",
                "expect_execution_revision",
                "expect_tasks_revision",
                "request_id",
                "json",
            ],
        );
    }
    if let Some(decide) = task
        .subcommand_matches("graph")
        .and_then(|graph| graph.subcommand_matches("decide"))
    {
        return validate_flag_operand_group(
            decide,
            has_terminator,
            &[
                "decision",
                "reason",
                "expect_graph_digest",
                "expect_execution_revision",
                "expect_tasks_revision",
                "request_id",
                "json",
            ],
        );
    }
    if let Some(cancel) = task
        .subcommand_matches("attempt")
        .and_then(|attempt| attempt.subcommand_matches("cancel"))
    {
        return validate_flag_operand_group(
            cancel,
            has_terminator,
            &["reason", "expect_execution_revision", "request_id", "json"],
        );
    }
    let command = task
        .subcommand_matches("attempt")
        .and_then(|attempt| attempt.subcommand_matches("inspect"))
        .or_else(|| {
            task.subcommand_matches("graph").and_then(|graph| {
                graph
                    .subcommand_matches("inspect")
                    .or_else(|| graph.subcommand_matches("export"))
            })
        });
    match command {
        Some(command) => validate_json_operand_group(command, has_terminator),
        None => Ok(()),
    }
}

fn validate_json_operand_group(
    inspect: &clap::ArgMatches,
    has_terminator: bool,
) -> std::result::Result<(), clap::Error> {
    validate_flag_operand_group(inspect, has_terminator, &["json"])
}

fn validate_flag_operand_group(
    inspect: &clap::ArgMatches,
    has_terminator: bool,
    names: &[&str],
) -> std::result::Result<(), clap::Error> {
    let Some(items) = inspect.indices_of("items") else {
        return Ok(());
    };
    let items = items.collect::<Vec<_>>();
    for name in names {
        if let Some(flags) = inspect.indices_of(name) {
            for flag in flags {
                let before = items.iter().any(|index| *index < flag);
                let after = items.iter().any(|index| *index > flag);
                if before && (after || has_terminator) {
                    return Err(Cli::command().error(
                    clap::error::ErrorKind::UnknownArgument,
                    "options must precede or follow the operand group, not interrupt it or precede a trailing terminator",
                ));
                }
            }
        }
    }
    Ok(())
}

fn non_operand_number(arguments: &[std::ffi::OsString]) -> bool {
    arguments
        .iter()
        .skip(1)
        .take_while(|arg| *arg != "--")
        .any(|arg| {
            arg.to_str().is_some_and(|value| {
                if !value.starts_with('-')
                    || value.starts_with("--")
                    || value.parse::<f64>().is_err()
                {
                    return false;
                }
                let tail = &value[1..];
                let tail = tail.strip_prefix('.').unwrap_or(tail);
                !tail.as_bytes().first().is_some_and(u8::is_ascii_digit)
            })
        })
}

fn validate_task_option_order(
    matches: &clap::ArgMatches,
    arguments: &[std::ffi::OsString],
) -> std::result::Result<(), clap::Error> {
    let Some(task) = matches.subcommand_matches("task") else {
        return Ok(());
    };
    let (command, flags): (&clap::ArgMatches, &[&str]) =
        if let Some(add) = task.subcommand_matches("add") {
            (
                add,
                &["owner", "notes", "expect_revision", "request_id", "json"],
            )
        } else if let Some(assign) = task.subcommand_matches("assign") {
            (assign, &["expect_revision", "request_id", "json"])
        } else {
            return Ok(());
        };
    let Some(items) = command.indices_of("items") else {
        return Ok(());
    };
    let items: Vec<_> = items.collect();
    let (Some(first), Some(last)) = (items.first(), items.last()) else {
        return Ok(());
    };
    let has_terminator = arguments.iter().any(|argument| argument == "--");
    let interrupted = flags.iter().any(|flag| {
        command.indices_of(flag).is_some_and(|indices| {
            indices
                .into_iter()
                .any(|index| index > *first && (index < *last || has_terminator))
        })
    });
    // The supported Python oracle accepts negative digit prefixes, including
    // exponent and trailing-dot forms, but does not treat -inf/-nan as operands.
    if interrupted || non_operand_number(arguments) {
        Err(Cli::command().error(clap::error::ErrorKind::UnknownArgument,
            "task options must precede or follow the operand group; use -- for option-like literals"))
    } else {
        Ok(())
    }
}

fn collection_exit(delivery: Delivery) -> u8 {
    if delivery == Delivery::DurabilityUncertain {
        2
    } else {
        0
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn job_remove_defaults_to_removal_with_explicit_dry_run_preview_and_no_apply_alias() {
        let cli = Cli::try_parse_from(["coven", "job", "remove", "job-target"]).unwrap();
        assert!(
            matches!(cli.command, Command::Job { command: Job::Remove { job_id, dry_run:false, json:false } } if job_id == "job-target")
        );
        let cli = Cli::try_parse_from([
            "coven",
            "job",
            "remove",
            "job-target",
            "--dry-run",
            "--json",
        ])
        .unwrap();
        assert!(
            matches!(cli.command, Command::Job { command: Job::Remove { job_id, dry_run:true, json:true } } if job_id == "job-target")
        );
        for args in [
            vec!["coven", "job", "remove"],
            vec!["coven", "job", "remove", "job-a", "job-b"],
            vec!["coven", "job", "remove", "/data/jobs/job-a"],
            vec!["coven", "job", "remove", ".coven/jobs/job-a"],
            vec![
                "coven",
                "job",
                "remove",
                "attempt-12345678-1234-4234-8234-123456789abc",
            ],
            vec!["coven", "job", "remove", "job-"],
            vec!["coven", "job", "remove", "job-target", "--apply"],
            vec![
                "coven",
                "job",
                "remove",
                "job-target",
                "--dry-run",
                "--apply",
            ],
            vec![
                "coven",
                "job",
                "remove",
                "job-target",
                "--dry-run",
                "--dry-run",
            ],
            vec!["coven", "job", "remove", "job-target", "--json", "--json"],
        ] {
            assert_eq!(
                Cli::try_parse_from(args)
                    .err()
                    .expect("invalid removal input")
                    .exit_code(),
                2
            );
        }
        for option in [
            "--force",
            "--cascade",
            "--cancel",
            "--execute",
            "--budget",
            "--store-root",
        ] {
            assert_eq!(
                Cli::try_parse_from(["coven", "job", "remove", "job-target", option])
                    .err()
                    .expect("no removal override")
                    .exit_code(),
                2
            );
        }
        assert!(Cli::try_parse_from(["coven", "attempt", "remove", "attempt-example"]).is_err());
    }

    #[test]
    fn removal_infrastructure_hints_preserve_partial_retirement_and_never_echo_content() {
        for code in [
            "job_remove_store_unavailable",
            "job_remove_identity_conflict",
            "job_remove_purge_interrupted",
            "job_remove_future_io_failure",
        ] {
            let output = job_removal_failure(code).unwrap();
            assert!(output.stdout.is_empty());
            assert_eq!(output.exit_code, 1);
            assert!(
                output.warnings[0].contains("ID may already be retired while artifacts remain")
            );
            assert!(
                output.warnings[0]
                    .contains("validated explicit resumption of the same known safe operation")
            );
            assert!(!output.warnings[0].contains("WITHOUT --dry-run"));
            assert!(!output.warnings[0].contains("--apply"));
            assert!(output.warnings[0].contains(
                "Logical bytes are not guaranteed reclaimed disk space or secure erasure"
            ));
            assert!(!output.warnings[0].contains("No agent was started"));
            assert!(!output.warnings[0].contains("no job directory was created"));
        }
        assert!(job_removal_failure("job_remove_bad\x1bPRIVATE_CONTENT").is_none());
        assert!(job_removal_failure("input_or_storage_unavailable").is_none());
        for code in [
            "job_remove_migration_reference",
            "job_remove_migration_alias_conflict",
            "job_remove_migration_scope_changed",
            "job_remove_migration_identity_conflict",
            "job_remove_migration_incomplete",
            "job_remove_migration_busy",
        ] {
            let output = job_removal_failure(code).unwrap();
            assert!(output.stdout.is_empty());
            assert_eq!(output.exit_code, 1);
            let text = &output.warnings[0];
            assert!(text.contains("unsettled/conflicting migration evidence"));
            assert!(text.contains("Only verified known associated legacy alias entries"));
            assert!(text.contains("ID may already be retired while artifacts remain"));
            assert!(text.contains("Reappearing aliases after completion require review"));
            assert!(!text.contains("migration associations, and"));
            assert!(!text.contains("WITHOUT --dry-run"));
        }
        assert!(
            job_removal_failure("job_remove_migration_reference")
                .unwrap()
                .warnings[0]
                .contains("Migration evidence is unsupported, incomplete or ambiguous")
        );
    }

    #[test]
    fn attempt_plan_requires_full_commit_and_absolute_target_with_no_runtime_overrides() {
        let base = "a".repeat(40);
        let args = vec![
            "coven",
            "attempt",
            "plan",
            "/source",
            "--base",
            base.as_str(),
            "--branch",
            "new-branch",
            "--path",
            "/target",
        ];
        let cli = Cli::try_parse_from(args.clone()).unwrap();
        assert!(
            matches!(cli.command, Command::Attempt { command: CheckoutAttemptCommand::Plan {
            source, base_commit, branch, target, timeout_seconds:600
        } } if source == PathBuf::from("/source") && base_commit == base && branch == "new-branch" && target == PathBuf::from("/target"))
        );
        for extra in [
            vec!["--json"],
            vec!["--workers", "2"],
            vec!["--workflow", "review"],
            vec!["--ygg-executable", "/fake/ygg"],
            vec!["--base", base.as_str()],
        ] {
            let mut invalid = args.clone();
            invalid.extend(extra);
            assert_eq!(
                Cli::try_parse_from(invalid)
                    .err()
                    .expect("invalid plan options")
                    .exit_code(),
                2
            );
        }
        for commit in ["HEAD", "abcd", "z000000000000000000000000000000000000000"] {
            assert!(
                Cli::try_parse_from([
                    "coven", "attempt", "plan", "/source", "--base", commit, "--branch", "new",
                    "--path", "/target"
                ])
                .is_err()
            );
        }
        assert!(
            Cli::try_parse_from([
                "coven",
                "attempt",
                "plan",
                "/source",
                "--base",
                base.as_str(),
                "--branch",
                "new",
                "--path",
                "relative"
            ])
            .is_err()
        );
    }

    #[test]
    fn attempt_run_requires_checkout_consent_and_one_task_even_in_dry_run() {
        let cli = Cli::try_parse_from([
            "coven",
            "attempt",
            "run",
            "--plan-file",
            "plan.json",
            "--apply-checkout",
            "--prompt=--literal",
            "--dry-run",
            "--json",
        ])
        .unwrap();
        assert!(
            matches!(cli.command, Command::Attempt { command: CheckoutAttemptCommand::Run {
            apply_checkout:true,prompt_file:None,prompt:Some(task),agent:coven::jobs::Agent::Djinn,
            timeout_seconds:600,max_output_bytes:4194304,dry_run:true,json:true,..
        } } if task == "--literal")
        );
        let cli = Cli::try_parse_from([
            "coven",
            "attempt",
            "run",
            "--plan-file",
            "plan.json",
            "--apply-checkout",
            "--prompt-file",
            "task.txt",
            "--from",
            "job-source",
            "--agent",
            "opencode",
        ])
        .unwrap();
        assert!(
            matches!(cli.command, Command::Attempt { command: CheckoutAttemptCommand::Run {
            prompt_file:Some(path),prompt:None,from_job:Some(id),agent:coven::jobs::Agent::OpenCode,dry_run:false,..
        } } if path == PathBuf::from("task.txt") && id == "job-source")
        );
        for extra in [
            vec!["--prompt", "task", "--dry-run"],
            vec!["--apply-checkout", "--dry-run"],
            vec!["--apply-checkout", "--prompt", "--dry-run"],
            vec!["--apply-checkout", "--prompt", "one", "--prompt", "two"],
            vec![
                "--apply-checkout",
                "--prompt-file",
                "task.txt",
                "--prompt",
                "task",
            ],
            vec!["--apply-checkout", "--prompt", "task", "--workers", "1"],
            vec![
                "--apply-checkout",
                "--prompt",
                "task",
                "--workflow",
                "implement-review",
            ],
            vec!["--apply-checkout", "--prompt", "task", "--source", "/other"],
            vec!["--apply-checkout", "--prompt", "task", "--base", "HEAD"],
            vec!["--apply-checkout", "--prompt", "task", "--branch", "other"],
            vec!["--apply-checkout", "--prompt", "task", "--path", "/other"],
            vec![
                "--apply-checkout",
                "--prompt",
                "task",
                "--executable",
                "/other",
            ],
            vec![
                "--apply-checkout",
                "--prompt",
                "task",
                "--plan-file",
                "other.json",
            ],
            vec![
                "--apply-checkout",
                "--prompt",
                "task",
                "--from",
                "job-a",
                "--from",
                "job-b",
            ],
            vec!["--apply-checkout", "--prompt", "task", "--agent", "unknown"],
            vec![
                "--apply-checkout",
                "--prompt",
                "task",
                "--timeout-seconds",
                "0",
            ],
            vec![
                "--apply-checkout",
                "--prompt",
                "task",
                "--max-output-bytes",
                "1023",
            ],
        ] {
            let mut args = vec!["coven", "attempt", "run", "--plan-file", "plan.json"];
            args.extend(extra);
            assert_eq!(
                Cli::try_parse_from(args)
                    .err()
                    .expect("invalid attempt run must fail before dispatch")
                    .exit_code(),
                2
            );
        }
    }

    #[test]
    fn attempt_inspection_ids_and_open_have_no_apply_or_checkout_override() {
        let id = "attempt-12345678-1234-4234-8234-123456789abc";
        for operation in ["show", "status", "cancel"] {
            let cli = Cli::try_parse_from(["coven", "attempt", operation, id, "--json"]).unwrap();
            assert!(
                matches!(cli.command,Command::Attempt{command:CheckoutAttemptCommand::Show{attempt_id,json:true}|CheckoutAttemptCommand::Status{attempt_id,json:true}|CheckoutAttemptCommand::Cancel{attempt_id,json:true}} if attempt_id==id)
            );
            assert!(
                Cli::try_parse_from(["coven", "attempt", operation, id, "--apply-checkout"])
                    .is_err()
            );
        }
        let cli = Cli::try_parse_from(["coven", "attempt", "open", id]).unwrap();
        assert!(
            matches!(cli.command,Command::Attempt{command:CheckoutAttemptCommand::Open{attempt_id}} if attempt_id==id)
        );
        assert!(Cli::try_parse_from(["coven", "attempt", "open", id, "--json"]).is_err());
        assert!(Cli::try_parse_from(["coven", "attempt", "list"]).is_err());
    }

    #[test]
    fn attempt_errors_retain_uncertainty_and_never_promise_no_checkout_effects() {
        for code in [
            "attempt_plan_invalid",
            "attempt_ygg_incompatible",
            "attempt_already_exists",
            "attempt_task_too_large",
            "attempt_provisioning_refused",
            "attempt_provisioning_unknown",
            "attempt_checkout_mismatch",
            "attempt_workflow_unqualified",
            "attempt_future_capture_failure",
        ] {
            let output = attempt_failure(code).unwrap();
            assert!(output.stdout.is_empty());
            assert_eq!(output.exit_code, 1);
            let text = &output.warnings[0];
            assert!(text.contains("effects may already exist"));
            assert!(text.contains("Do not automatically retry apply"));
            assert!(text.contains("not frozen per file"));
            assert!(!text.contains("No agent was started"));
            assert!(!text.contains("no job directory was created"));
        }
        assert!(attempt_failure("job_control_unconfirmed").is_none());
        assert!(attempt_failure("attempt_bad\x1bPRIVATE_TASK").is_none());
        let input = attempt_input_hint(job_inline_failure("job_prompt_blank").unwrap());
        assert!(!input.warnings[0].contains("No agent was started"));
        assert!(!input.warnings[0].contains("no job directory was created"));
        assert!(input.warnings[0].contains("does not establish attempt/checkout effects"));
        let source = attempt_input_hint(
            job_source_failure("job_context_source_job_missing", "job-source").unwrap(),
        );
        assert!(source.warnings[0].contains("Requested --from: \"job-source\""));
        assert!(!source.warnings[0].contains("No agent was started"));
    }

    #[test]
    fn review_workflow_is_explicit_single_stage_and_keeps_input_and_worker_conflicts() {
        let cli = Cli::try_parse_from([
            "coven",
            "job",
            "run",
            "--prompt",
            "review changes",
            "--workflow",
            "review",
            "--from",
            "job-source",
            "--dry-run",
            "--json",
        ])
        .unwrap();
        assert!(matches!(cli.command, Command::Job { command: Job::Run {
            workflow: Some(JobWorkflow::Review), workers: 1, from_job: Some(id), dry_run: true, json: true, ..
        } } if id == "job-source"));
        for workers in ["1", "2"] {
            for reversed in [false, true] {
                let mut args = vec!["coven", "job", "run", "--prompt-file", "task.txt"];
                if reversed {
                    args.extend(["--workers", workers, "--workflow", "review"]);
                } else {
                    args.extend(["--workflow", "review", "--workers", workers]);
                }
                assert_eq!(
                    Cli::try_parse_from(args)
                        .err()
                        .expect("explicit workers conflict")
                        .exit_code(),
                    2
                );
            }
        }
        for args in [
            vec![
                "coven",
                "job",
                "run",
                "--workflow",
                "review",
                "--prompt",
                "--dry-run",
            ],
            vec![
                "coven",
                "job",
                "run",
                "--workflow",
                "review",
                "--from",
                "job-source",
            ],
            vec![
                "coven",
                "job",
                "run",
                "--workflow",
                "review",
                "--prompt",
                "task",
                "--prompt-file",
                "task.txt",
            ],
            vec![
                "coven",
                "job",
                "run",
                "--workflow",
                "review",
                "--workflow",
                "review",
                "--prompt",
                "task",
            ],
        ] {
            assert_eq!(
                Cli::try_parse_from(args)
                    .err()
                    .expect("invalid input/workflow")
                    .exit_code(),
                2
            );
        }
    }

    #[test]
    fn review_only_error_hints_expect_dirty_changes_not_clean_implementation_start() {
        for code in [
            "job_review_no_workspace_changes",
            "job_review_workspace_not_clean",
            "job_review_capture_unstable",
            "job_review_changes_over_budget",
            "job_review_nonignored_special_file",
            "job_review_tree_scan_limit",
            "job_review_tree_scan_budget_insufficient",
            "job_review_ignore_query_limit",
            "job_review_ignore_query_budget_insufficient",
            "job_review_nested_repository_unsupported",
            "job_review_path_not_utf8",
        ] {
            let output = job_implement_review_failure(code, Some(JobWorkflow::Review)).unwrap();
            let warning = &output.warnings[0];
            assert!(output.stdout.is_empty());
            assert_eq!(output.exit_code, 1);
            assert!(warning.contains("Review-only requires existing dirty changes"));
            assert!(!warning.contains("requires a clean Git"));
            assert!(!warning.contains("No agent was started"));
            assert!(!warning.contains("no job directory was created"));
        }
        let noop = job_implement_review_failure(
            "job_review_no_workspace_changes",
            Some(JobWorkflow::Review),
        )
        .unwrap();
        assert!(noop.warnings[0].contains("no supported existing workspace changes"));
        let implement = job_implement_review_failure(
            "job_review_workspace_not_clean",
            Some(JobWorkflow::ImplementReview),
        )
        .unwrap();
        assert!(implement.warnings[0].contains("requires a clean Git toplevel"));
    }

    #[test]
    fn implement_review_workflow_is_explicit_closed_and_conflicts_with_explicit_workers() {
        let cli = Cli::try_parse_from([
            "coven",
            "job",
            "run",
            "--prompt",
            "implement",
            "--workflow",
            "implement-review",
            "--dry-run",
            "--json",
        ])
        .unwrap();
        assert!(matches!(
            cli.command,
            Command::Job {
                command: Job::Run {
                    workflow: Some(JobWorkflow::ImplementReview),
                    workers: 1,
                    dry_run: true,
                    json: true,
                    ..
                }
            }
        ));
        let default =
            Cli::try_parse_from(["coven", "job", "run", "--prompt-file", "task.txt"]).unwrap();
        assert!(matches!(
            default.command,
            Command::Job {
                command: Job::Run {
                    workflow: None,
                    workers: 1,
                    ..
                }
            }
        ));
        let research = Cli::try_parse_from([
            "coven",
            "job",
            "run",
            "--prompt",
            "research",
            "--workers",
            "2",
        ])
        .unwrap();
        assert!(matches!(
            research.command,
            Command::Job {
                command: Job::Run {
                    workflow: None,
                    workers: 2,
                    ..
                }
            }
        ));
        for workers in ["1", "2"] {
            for reversed in [false, true] {
                let mut args = vec!["coven", "job", "run", "--prompt", "task"];
                if reversed {
                    args.extend(["--workers", workers, "--workflow", "implement-review"]);
                } else {
                    args.extend(["--workflow", "implement-review", "--workers", workers]);
                }
                assert_eq!(
                    Cli::try_parse_from(args)
                        .err()
                        .expect("explicit workers conflict")
                        .exit_code(),
                    2
                );
            }
        }
        for extra in [
            vec!["--workflow", "unknown"],
            vec![
                "--workflow",
                "implement-review",
                "--workflow",
                "implement-review",
            ],
            vec!["--workflow", "implement-review", "--prompt", "--dry-run"],
        ] {
            let mut args = vec!["coven", "job", "run", "--prompt-file", "task.txt"];
            args.extend(extra);
            assert_eq!(
                Cli::try_parse_from(args)
                    .err()
                    .expect("invalid workflow/input")
                    .exit_code(),
                2
            );
        }
        assert_eq!(
            Cli::try_parse_from([
                "coven",
                "job",
                "run",
                "--workflow",
                "implement-review",
                "--prompt",
                "--dry-run"
            ])
            .err()
            .expect("dry-run must not become inline task text")
            .exit_code(),
            2
        );
    }

    #[test]
    fn implement_review_error_family_is_helpful_without_false_preflight_or_body_claims() {
        for (code, cause) in [
            (
                "job_review_workspace_not_clean",
                "staged, unstaged, or nonignored untracked changes",
            ),
            (
                "job_review_requires_git_toplevel",
                "not a subdirectory or a non-Git directory",
            ),
            (
                "job_review_store_inside_repository",
                "job-store namespace outside",
            ),
            (
                "job_review_git_not_found",
                "Git command could not be found on PATH",
            ),
            ("job_review_head_invalid", "unborn or invalid HEAD"),
            (
                "job_review_git_filters_unsupported",
                "Configured Git filters are unsupported",
            ),
            (
                "job_review_index_unsupported",
                "unmerged entries or submodules",
            ),
            ("job_review_changed_paths_limit", "exceed the 32-path limit"),
            (
                "job_review_changes_over_budget",
                "exceeds the 24 KiB budget",
            ),
            ("job_review_capture_unstable", "Workspace contents changed"),
            (
                "job_review_nonignored_special_file",
                "nonignored special file, such as a FIFO",
            ),
            (
                "job_review_tree_scan_limit",
                "entry, depth, path-length, or aggregate-pathname limit",
            ),
            (
                "job_review_tree_scan_budget_insufficient",
                "mandatory remaining captures cannot fit the current audit budget",
            ),
            (
                "job_review_ignore_query_limit",
                "bounded Git ignore-classification queries",
            ),
            (
                "job_review_ignore_query_budget_insufficient",
                "mandatory remaining captures cannot fit the current query budget",
            ),
            (
                "job_review_nested_repository_unsupported",
                "unsupported nested repository boundary",
            ),
            (
                "job_review_path_not_utf8",
                "workspace path cannot be represented",
            ),
            (
                "job_review_repository_changed",
                "HEAD or repository identity changed",
            ),
            (
                "job_review_generated_prompt_too_large",
                "not silently truncated or summarized",
            ),
            (
                "job_review_future_capture_failure",
                "could not complete its repository",
            ),
            (
                "job_implement_review_capture_changed",
                "could not complete its repository",
            ),
        ] {
            let output =
                job_implement_review_failure(code, Some(JobWorkflow::ImplementReview)).unwrap();
            assert!(output.stdout.is_empty());
            assert_eq!(output.exit_code, 1);
            assert!(output.warnings[0].contains(cause), "{code}");
            assert!(output.warnings[0].contains("clean Git toplevel with an existing HEAD"));
            assert!(output.warnings[0].contains("retain any prepared job artifacts"));
            assert!(output.warnings[0].contains("writes may already have occurred"));
            assert!(!output.warnings[0].contains("No agent was started"));
            assert!(!output.warnings[0].contains("no job directory was created"));
            if matches!(
                code,
                "job_review_nonignored_special_file"
                    | "job_review_tree_scan_limit"
                    | "job_review_tree_scan_budget_insufficient"
                    | "job_review_ignore_query_limit"
                    | "job_review_ignore_query_budget_insufficient"
                    | "job_review_nested_repository_unsupported"
                    | "job_review_path_not_utf8"
            ) {
                assert!(output.warnings[0].contains("Ignored content is not reviewed"));
                assert!(!output.warnings[0].contains("delete the FIFO"));
                assert!(!output.warnings[0].contains("git reset"));
            }
        }
        assert!(job_implement_review_failure("input_or_storage_unavailable", None).is_none());
        assert!(job_implement_review_failure("job_implement_review_bad\x1b", None).is_none());
        assert!(
            job_implement_review_failure("job_review_bad\x1bPRIVATE_TASK_TEXT", None).is_none()
        );
    }

    #[test]
    fn job_task_input_group_requires_exactly_one_file_or_inline_value() {
        let file =
            Cli::try_parse_from(["coven", "job", "run", "--prompt-file", "task.txt"]).unwrap();
        assert!(
            matches!(file.command, Command::Job { command: Job::Run { prompt_file: Some(path), prompt: None, .. } } if path == PathBuf::from("task.txt"))
        );
        let inline = Cli::try_parse_from([
            "coven",
            "job",
            "run",
            "--prompt",
            "literal\n$HOME",
            "--from",
            "job-source",
            "--dry-run",
        ])
        .unwrap();
        assert!(
            matches!(inline.command, Command::Job { command: Job::Run { prompt_file: None, prompt: Some(text), from_job: Some(id), dry_run: true, .. } } if text == "literal\n$HOME" && id == "job-source")
        );
        for extra in [
            vec![],
            vec!["--from", "job-source"],
            vec!["--prompt-file", "task.txt", "--prompt", "literal"],
            vec!["--prompt", "one", "--prompt", "two"],
            vec!["--prompt-file", "one", "--prompt-file", "two"],
            vec!["--prompt", "--dry-run"],
        ] {
            let mut args = vec!["coven", "job", "run"];
            args.extend(extra);
            let error = Cli::try_parse_from(args)
                .err()
                .expect("invalid task input must be rejected");
            assert_eq!(error.exit_code(), 2);
        }
        let explicit = Cli::try_parse_from([
            "coven",
            "job",
            "run",
            "--prompt=--literal",
            "--dry-run",
            "--json",
        ])
        .unwrap();
        assert!(
            matches!(explicit.command, Command::Job { command: Job::Run { prompt: Some(text), dry_run: true, json: true, .. } } if text == "--literal")
        );
        for both in [false, true] {
            let mut cli =
                Cli::try_parse_from(["coven", "job", "run", "--prompt-file", "task.txt"]).unwrap();
            if let Command::Job {
                command:
                    Job::Run {
                        prompt_file,
                        prompt,
                        ..
                    },
            } = &mut cli.command
            {
                if both {
                    *prompt = Some("INLINE_PRIVATE_INPUT".into());
                } else {
                    *prompt_file = None;
                }
            }
            match run(cli) {
                Err(error) => assert_eq!(error.code(), "invalid_cli_arguments"),
                Ok(_) => panic!("manually constructed invalid input pair must be refused"),
            }
        }
    }

    #[test]
    fn inline_error_hints_never_claim_a_missing_file_or_echo_task_text() {
        for code in [
            "job_prompt_blank",
            "job_inline_prompt_too_large",
            "job_managed_prompt_too_large",
        ] {
            let output = job_inline_failure(code).unwrap();
            assert!(output.stdout.is_empty());
            assert_eq!(output.exit_code, 1);
            assert!(
                output.warnings[0]
                    .contains("No agent was started and no job directory was created")
            );
            assert!(!output.warnings[0].contains("Requested --prompt-file"));
            assert!(!output.warnings[0].contains("not found"));
        }
        for code in [
            "input_or_storage_unavailable",
            "job_prompt_file_not_found",
            "job_control_unconfirmed",
        ] {
            assert!(job_inline_failure(code).is_none());
        }
        assert!(
            job_inline_failure("job_inline_prompt_too_large")
                .unwrap()
                .warnings[0]
                .contains("64 KiB UTF-8 byte limit")
        );
    }

    #[test]
    fn job_from_selects_one_saved_id_for_a_fresh_job_without_changing_workspace() {
        let cli =
            Cli::try_parse_from(["coven", "job", "run", "--prompt-file", "next.txt"]).unwrap();
        assert!(matches!(
            cli.command,
            Command::Job {
                command: Job::Run { from_job: None, .. }
            }
        ));
        let cli = Cli::try_parse_from([
            "coven",
            "job",
            "run",
            "/new/project",
            "--prompt-file",
            "next.txt",
            "--from",
            "job-research",
            "--workers",
            "2",
            "--dry-run",
            "--json",
        ])
        .unwrap();
        assert!(matches!(cli.command, Command::Job { command: Job::Run {
            workspace, from_job: Some(id), workers: 2, dry_run: true, json: true, ..
        } } if workspace == PathBuf::from("/new/project") && id == "job-research"));
        assert!(
            Cli::try_parse_from([
                "coven",
                "job",
                "run",
                "--prompt-file",
                "next.txt",
                "--from",
                "job-a",
                "--from",
                "job-b",
            ])
            .is_err()
        );
        assert!(
            Cli::try_parse_from(["coven", "job", "run", "--prompt-file", "next.txt", "--from"])
                .is_err()
        );
    }

    #[test]
    fn source_input_errors_are_safe_explanatory_preflight_only_outputs() {
        for code in [
            "job_context_source_id_invalid",
            "job_context_source_job_missing",
            "job_context_source_job_unavailable",
            "job_context_source_record_invalid",
            "job_context_source_not_terminal",
            "job_context_source_inconsistent",
            "job_context_source_answer_missing",
            "job_context_source_answer_type",
            "job_context_source_answer_read",
            "job_context_source_answer_not_private",
            "job_context_source_answer_not_utf8",
            "job_context_source_answer_empty",
            "job_context_new_task_not_utf8",
            "job_context_new_task_blank",
            "job_context_prompt_too_large",
            "job_managed_prompt_too_large",
        ] {
            let output = job_source_failure(code, "job-source").unwrap();
            assert!(output.stdout.is_empty());
            assert_eq!(output.exit_code, 1);
            assert_eq!(output.warnings.len(), 1);
            assert!(output.warnings[0].contains("Requested --from: \"job-source\""));
            assert!(
                output.warnings[0]
                    .contains("No agent was started and no job directory was created")
            );
            assert!(!output.warnings[0].contains("control.sock"));
            assert!(!output.warnings[0].contains("instance_id"));
        }
        for code in [
            "input_or_storage_unavailable",
            "job_control_unconfirmed",
            "job_context_snapshot_write_failed",
        ] {
            assert!(job_source_failure(code, "job-source").is_none());
        }
        let requested = "bad-\"\n\x1b\u{202e}\u{1f980}";
        let output = job_source_failure("job_context_source_id_invalid", requested).unwrap();
        let warning = &output.warnings[0];
        assert!(warning.is_ascii());
        assert!(!warning.contains('\x1b'));
        assert!(!warning.contains('\n'));
        let quoted = warning
            .split_once("Requested --from: ")
            .unwrap()
            .1
            .split_once(". The --from")
            .unwrap()
            .0;
        assert_eq!(serde_json::from_str::<String>(quoted).unwrap(), requested);
        let managed = job_source_failure("job_managed_prompt_too_large", "job-source").unwrap();
        assert!(managed.warnings[0].contains("complete assembled task, including saved context"));
        assert!(managed.warnings[0].contains("--workers 1"));
    }

    #[test]
    fn job_status_and_cancel_are_id_queries_with_explicit_json_output() {
        for operation in ["status", "cancel"] {
            for json in [false, true] {
                let mut args = vec!["coven", "job", operation, "job-example"];
                if json {
                    args.push("--json");
                }
                let cli = Cli::try_parse_from(args).unwrap();
                let (job_id, parsed) = match cli.command {
                    Command::Job {
                        command: Job::Status { job_id, json } | Job::Cancel { job_id, json },
                    } => (job_id, json),
                    _ => panic!("expected owner status or cancellation request"),
                };
                assert_eq!(job_id, "job-example");
                assert_eq!(parsed, json);
            }
            assert!(Cli::try_parse_from(["coven", "job", operation]).is_err());
            assert!(
                Cli::try_parse_from(["coven", "job", operation, "job-example", "--pid", "123"])
                    .is_err()
            );
            assert!(
                Cli::try_parse_from(["coven", "job", operation, "job-example", "--force"]).is_err()
            );
        }
    }

    #[test]
    fn job_run_defaults_workspace_to_invocation_cwd_and_queries_accept_ids() {
        let cli = Cli::try_parse_from(["coven", "job", "run", "--prompt-file", "task.md"]).unwrap();
        assert!(
            matches!(cli.command, Command::Job { command: Job::Run { workspace, workers: 1, dry_run: false, .. } } if workspace == PathBuf::from("."))
        );
        for operation in ["show", "children"] {
            let cli =
                Cli::try_parse_from(["coven", "job", operation, "job-example", "--json"]).unwrap();
            assert!(
                matches!(cli.command, Command::Job { command: Job::Show { job_directory, json: true } | Job::Children { job_directory, json: true } } if job_directory == PathBuf::from("job-example"))
            );
        }
    }

    #[test]
    fn job_store_list_open_and_migrate_have_explicit_scopes_and_limits() {
        let cli = Cli::try_parse_from(["coven", "job", "list"]).unwrap();
        assert!(matches!(
            cli.command,
            Command::Job {
                command: Job::List {
                    limit: 50,
                    json: false
                }
            }
        ));
        let cli =
            Cli::try_parse_from(["coven", "job", "list", "--limit", "256", "--json"]).unwrap();
        assert!(matches!(
            cli.command,
            Command::Job {
                command: Job::List {
                    limit: 256,
                    json: true
                }
            }
        ));
        for limit in ["0", "257", "-1"] {
            assert!(Cli::try_parse_from(["coven", "job", "list", "--limit", limit]).is_err());
        }
        let cli = Cli::try_parse_from(["coven", "job", "open", "job-example"]).unwrap();
        assert!(
            matches!(cli.command, Command::Job { command: Job::Open { job_id } } if job_id == "job-example")
        );
        assert!(Cli::try_parse_from(["coven", "job", "open", "job-example", "--json"]).is_err());
        let cli =
            Cli::try_parse_from(["coven", "job", "migrate", "/project", "--dry-run", "--json"])
                .unwrap();
        assert!(
            matches!(cli.command, Command::Job { command: Job::Migrate { workspace, dry_run: true, json: true } } if workspace == PathBuf::from("/project"))
        );
        assert!(Cli::try_parse_from(["coven", "job", "migrate", "--dry-run"]).is_err());
        assert_eq!(
            job_inspection_exit(&serde_json::json!({"inspection": {"suggested_exit_code": 0}})),
            0
        );
        assert_eq!(
            job_inspection_exit(&serde_json::json!({"inspection": {"suggested_exit_code": 1}})),
            1
        );
        assert_eq!(job_inspection_exit(&serde_json::json!({})), 1);
    }

    #[test]
    fn job_children_accepts_only_record_inspection_options() {
        for json in [false, true] {
            let mut args = vec![
                "coven",
                "job",
                "children",
                "/project/.coven/jobs/job-parent",
            ];
            if json {
                args.push("--json");
            }
            let cli = Cli::try_parse_from(args).unwrap();
            let Command::Job {
                command:
                    Job::Children {
                        job_directory,
                        json: parsed,
                    },
            } = cli.command
            else {
                panic!("expected job children");
            };
            assert_eq!(
                job_directory,
                PathBuf::from("/project/.coven/jobs/job-parent")
            );
            assert_eq!(parsed, json);
        }
        assert!(Cli::try_parse_from(["coven", "job", "children", "/job", "--dry-run"]).is_err());
        assert!(
            Cli::try_parse_from(["coven", "job", "children", "/job", "--agent", "djinn"]).is_err()
        );
    }

    #[test]
    fn jobs_default_to_human_output_with_explicit_json_opt_in() {
        for json in [false, true] {
            let mut args = vec![
                "coven",
                "job",
                "run",
                "/project",
                "--prompt-file",
                "/prompt",
            ];
            if json {
                args.push("--json");
            }
            let cli = Cli::try_parse_from(args).unwrap();
            let Command::Job {
                command:
                    Job::Run {
                        agent,
                        workers,
                        dry_run,
                        json: parsed,
                        ..
                    },
            } = cli.command
            else {
                panic!("expected job run");
            };
            assert!(matches!(agent, coven::jobs::Agent::Djinn));
            assert_eq!(workers, 1);
            assert!(!dry_run);
            assert_eq!(parsed, json);
            let mut args = vec!["coven", "job", "show", "/project/.coven/jobs/job-one"];
            if json {
                args.push("--json");
            }
            let cli = Cli::try_parse_from(args).unwrap();
            assert!(
                matches!(cli.command, Command::Job { command: Job::Show { json: parsed, .. } } if parsed == json)
            );
        }
        let cli = Cli::try_parse_from([
            "coven",
            "job",
            "run",
            "/project",
            "--prompt-file",
            "/prompt",
            "--agent",
            "opencode",
            "--dry-run",
            "--json",
        ])
        .unwrap();
        assert!(matches!(
            cli.command,
            Command::Job {
                command: Job::Run {
                    agent: coven::jobs::Agent::OpenCode,
                    dry_run: true,
                    json: true,
                    ..
                }
            }
        ));
    }

    #[test]
    fn job_workers_selects_single_or_fixed_managed_workflow_only() {
        for workers in ["1", "2"] {
            let cli = Cli::try_parse_from([
                "coven",
                "job",
                "run",
                "/project",
                "--prompt-file",
                "/prompt",
                "--workers",
                workers,
                "--dry-run",
                "--json",
            ])
            .unwrap();
            assert!(matches!(cli.command, Command::Job { command: Job::Run {
                workers: selected, dry_run: true, json: true, ..
            } } if selected.to_string() == workers));
        }
        for workers in ["0", "3", "-1", "256"] {
            assert!(
                Cli::try_parse_from([
                    "coven",
                    "job",
                    "run",
                    "/project",
                    "--prompt-file",
                    "/prompt",
                    "--workers",
                    workers,
                ])
                .is_err()
            );
        }
    }

    #[test]
    fn integration_setup_is_explicit_and_preview_first() {
        for operation in ["plan", "enable", "disable"] {
            let cli = Cli::try_parse_from(["coven", "integration", operation]).unwrap();
            let Command::Integration { command } = cli.command else {
                panic!("expected integration");
            };
            let options = match command {
                Integration::Plan(options)
                | Integration::Enable(options)
                | Integration::Disable(options) => options,
                Integration::Runtime { .. } => panic!("expected setup operation"),
            };
            assert!(!options.apply);
            assert!(options.kitsune_config.is_none());
            assert!(options.executable.is_none());
            assert!(options.state_root.is_none());
        }
        assert!(Cli::try_parse_from(["coven", "integration", "enable", "--apply"]).is_ok());
        assert!(Cli::try_parse_from(["coven", "integration", "runtime"]).is_ok());
    }

    #[test]
    fn reporter_routes_are_explicit_and_mutually_exclusive() {
        for route in [
            vec!["agent", "report-native"],
            vec!["agent", "report", "--provider", "claude"],
            vec![
                "agent",
                "report-extension",
                "--provider",
                "pi",
                "--event",
                "session_start",
            ],
        ] {
            let parse = |extra: &[&str]| {
                Cli::try_parse_from([vec!["coven"], route.clone(), extra.to_vec()].concat())
            };
            assert!(parse(&[]).is_err());
            assert!(parse(&["--socket", "/private/receiver"]).is_ok());
            assert!(parse(&["--from-kitsune"]).is_ok());
            assert!(parse(&["--from-kitsune", "--state-root", "/private/state"]).is_ok());
            assert!(parse(&["--state-root", "/private/state"]).is_err());
            assert!(parse(&["--socket", "/private/receiver", "--from-kitsune"]).is_err());
        }
    }

    #[test]
    fn provider_installers_select_environment_routes_without_manual_socket_pins() {
        for route in [
            vec![
                "agent",
                "hooks",
                "plan",
                "--provider",
                "claude",
                "--config-root",
                "/provider",
            ],
            vec![
                "agent",
                "hooks",
                "install",
                "--provider",
                "codex",
                "--config-root",
                "/provider",
            ],
            vec![
                "agent",
                "hooks",
                "install",
                "--provider",
                "copilot",
                "--config-root",
                "/provider",
            ],
            vec![
                "agent",
                "extensions",
                "plan",
                "--provider",
                "pi",
                "--extension-root",
                "/provider",
            ],
            vec![
                "agent",
                "extensions",
                "install",
                "--provider",
                "opencode",
                "--extension-root",
                "/provider",
            ],
        ] {
            assert!(
                Cli::try_parse_from(
                    [vec!["coven"], route.clone(), vec!["--from-kitsune"]].concat(),
                )
                .is_ok()
            );
            assert!(
                Cli::try_parse_from(
                    [
                        vec!["coven"],
                        route,
                        vec!["--from-kitsune", "--socket", "/receiver"]
                    ]
                    .concat(),
                )
                .is_err()
            );
        }
        assert_eq!(
            installer_endpoint(None, true, None).unwrap(),
            Some(coven::integration_route::installed_pin(None).unwrap()),
        );
        assert!(installer_endpoint(Some("/receiver".into()), true, None).is_err());
    }

    #[test]
    fn lead_operations_only_decode_selected_operands_and_clear_overrides() {
        for (items, expected) in [
            (vec![], "show"),
            (vec!["show", "ignored"], "show"),
            (vec!["status", "ignored"], "show"),
            (vec!["clear", "ignored"], "clear"),
            (vec!["remove", "ignored"], "clear"),
            (vec!["unset", "ignored"], "clear"),
            (vec!["set"], "set"),
            (vec!["set", "Legacy_ID", "ignored"], "Legacy_ID"),
            (vec!["Legacy_ID", "ignored"], "Legacy_ID"),
        ] {
            let items = items.into_iter().map(PathBuf::from).collect::<Vec<_>>();
            let operation = lead_operation(&items, false).unwrap();
            match operation {
                lead::Operation::Show => assert_eq!(expected, "show"),
                lead::Operation::Clear => assert_eq!(expected, "clear"),
                lead::Operation::Set(id) => assert_eq!(expected, id),
            }
            assert!(matches!(
                lead_operation(&items, true).unwrap(),
                lead::Operation::Clear
            ));
        }
    }

    #[cfg(unix)]
    #[test]
    fn lead_ignored_bad_utf8_operands_are_not_decoded() {
        use std::os::unix::ffi::OsStringExt;
        let invalid = PathBuf::from(std::ffi::OsString::from_vec(vec![0xff]));
        assert!(matches!(
            lead_operation(std::slice::from_ref(&invalid), true).unwrap(),
            lead::Operation::Clear
        ));
        for first in ["show", "status", "clear", "remove", "unset", "Legacy_ID"] {
            assert!(lead_operation(&[PathBuf::from(first), invalid.clone()], false).is_ok());
        }
        assert_eq!(
            lead_operation(&[PathBuf::from("set"), invalid], false)
                .err()
                .unwrap(),
            coven::Error::non_unicode_operand()
        );
    }

    #[test]
    fn runtime_missing_text_is_refused_before_dispatch() {
        for route in [&["suggest"][..], &["send"], &["agent", "send"]] {
            let args = [&["coven"][..], route, &["one"]].concat();
            let error = run(Cli::try_parse_from(args).unwrap()).err().unwrap();
            assert_eq!(error, coven::Error::invalid_cli_arguments());
        }
    }

    #[test]
    fn runtime_results_keep_literal_bodies_exit_status_and_one_terminal_lf() {
        for code in [0, 1, 2] {
            let body = "{\n  \"literal\": \"caf\u{e9}\"\n}";
            let output = command_output(body.to_owned(), code);
            assert_eq!(output.stdout, body);
            assert_eq!(output.exit_code, code);
            assert!(output.warnings.is_empty());
            let mut bytes = Vec::new();
            write_stdout(&mut bytes, &output.stdout, false).unwrap();
            assert_eq!(bytes, format!("{body}\n").as_bytes());
        }
    }

    #[test]
    fn workspace_parser_keeps_history_flags_and_defers_message_arity() {
        let Cli {
            command: Command::Goal { items },
        } = Cli::try_parse_from(["coven", "goal"]).unwrap()
        else {
            panic!("expected goal");
        };
        assert!(items.is_empty());
        assert!(Cli::try_parse_from(["coven", "message"]).is_err());
        let Cli {
            command: Command::Message { items },
        } = Cli::try_parse_from(["coven", "message", "one"]).unwrap()
        else {
            panic!("expected message");
        };
        assert_eq!(items, [PathBuf::from("one")]);
        let Cli {
            command:
                Command::Messages {
                    workspace,
                    pretty,
                    raw,
                },
        } = Cli::try_parse_from(["coven", "messages", "--ra", "", "--pretty", "--raw"]).unwrap()
        else {
            panic!("expected messages");
        };
        assert_eq!(workspace, PathBuf::from(""));
        assert!(pretty && raw);
        for args in [
            vec!["coven", "goal", "--json"],
            vec!["coven", "message", "--json", "a", "b", "c"],
            vec!["coven", "events", "one", "two"],
            vec!["coven", "status", "--raw"],
        ] {
            assert!(Cli::try_parse_from(args).is_err());
        }
    }

    #[test]
    fn stdout_writer_preserves_literal_empty_and_newline_contracts() {
        for (text, literal, expected) in [
            ("", true, ""),
            ("", false, ""),
            ("tail", true, "tail"),
            ("tail\n", true, "tail\n"),
            ("\n\n", true, "\n\n"),
            ("caf\u{e9}\u{1b}[0m", true, "caf\u{e9}\u{1b}[0m"),
            ("report", false, "report\n"),
        ] {
            let mut bytes = Vec::new();
            write_stdout(&mut bytes, text, literal).unwrap();
            assert_eq!(bytes, expected.as_bytes());
        }
        struct Broken;
        impl Write for Broken {
            fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
                Err(std::io::ErrorKind::BrokenPipe.into())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        assert!(write_stdout(&mut Broken, "published", true).is_err());
        assert!(write_stdout(&mut Broken, "", true).is_ok());
        struct DeferredFailure(Vec<u8>);
        impl Write for DeferredFailure {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                self.0.extend_from_slice(bytes);
                Ok(bytes.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Err(std::io::ErrorKind::BrokenPipe.into())
            }
        }
        let mut deferred = DeferredFailure(Vec::new());
        assert!(write_stdout(&mut deferred, "short tail", true).is_err());
        assert_eq!(deferred.0, b"short tail");
    }

    #[test]
    fn init_parser_retains_defaults_and_every_compatibility_flag() {
        let Cli {
            command:
                Command::Init {
                    workspace,
                    name,
                    agents,
                    opencode_command,
                    multiplexer,
                    example,
                    blank,
                    force,
                },
        } = Cli::try_parse_from(["coven", "init"]).unwrap()
        else {
            panic!("expected init");
        };
        let defaults = init::Options::default();
        assert_eq!(workspace, PathBuf::from("."));
        assert_eq!(name, defaults.name);
        assert_eq!(agents, defaults.agents);
        assert_eq!(opencode_command, defaults.opencode_command);
        assert_eq!(multiplexer, defaults.multiplexer);
        assert_eq!(example, defaults.example);
        assert!(!blank && !force);

        let Cli {
            command:
                Command::Init {
                    workspace,
                    name,
                    agents,
                    opencode_command,
                    multiplexer,
                    example,
                    blank,
                    force,
                },
        } = Cli::try_parse_from([
            "coven",
            "init",
            "--name",
            "old",
            "",
            "--name",
            "new",
            "--ag",
            "Alice,Bob",
            "--opencode-c",
            "oc --model demo",
            "--multi",
            "tmux",
            "--example",
            "unsupported",
            "--blank",
            "--blank",
            "--force",
        ])
        .unwrap()
        else {
            panic!("expected init");
        };
        assert_eq!(workspace, PathBuf::from(""));
        assert_eq!(name.as_deref(), Some("new"));
        assert_eq!(agents, "Alice,Bob");
        assert_eq!(opencode_command, "oc --model demo");
        assert_eq!(multiplexer, "tmux");
        assert_eq!(example, "unsupported");
        assert!(blank && force);
        for args in [
            vec!["coven", "init", "--json"],
            vec!["coven", "init", "--multiplexer", "TMUX"],
            vec!["coven", "init", "one", "two"],
            vec!["coven", "init", "--name"],
        ] {
            assert!(Cli::try_parse_from(args).is_err());
        }
    }

    use super::*;
    #[test]
    fn uncertain_capture_has_exit_two_not_success_or_rejection() {
        assert_eq!(collection_exit(Delivery::DurabilityUncertain), 2);
        assert_eq!(collection_exit(Delivery::Committed), 0);
    }

    #[test]
    fn action_inspection_operands_do_not_require_a_workspace_marker() {
        let id = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        for (operands, workspace) in [
            (vec![id], "."),
            (vec!["", id], ""),
            (vec!["/workspace with spaces", id], "/workspace with spaces"),
        ] {
            let args = [vec!["coven", "action", "inspect"], operands, vec!["--json"]].concat();
            let cli = Cli::try_parse_from(args).unwrap();
            let Command::Action {
                command:
                    Action::Inspect {
                        workspace_or_action,
                        action_id,
                        ..
                    },
            } = cli.command
            else {
                panic!("wrong command");
            };
            let (actual_workspace, actual_id) =
                action_arguments(workspace_or_action, action_id).unwrap();
            assert_eq!(actual_workspace, PathBuf::from(workspace));
            assert_eq!(actual_id, id);
        }
    }

    #[test]
    fn checkpoint_parser_defers_arity_but_preserves_option_grouping() {
        for args in [
            vec!["--json"],
            vec!["--json", "workspace", "review"],
            vec!["workspace", "review", "--json"],
            vec!["workspace", "review", "extra", "--json"],
            vec!["--json", "--", "workspace", "-"],
            vec!["--json", "workspace", "--"],
            vec!["--j"],
            vec!["--js", "workspace", "review"],
            vec!["workspace", "--jso"],
            vec!["", "review", "--json"],
        ] {
            let argv = [vec!["coven", "checkpoint", "inspect"], args].concat();
            let has_terminator = argv.contains(&"--");
            let matches = Cli::command().try_get_matches_from(argv).unwrap();
            validate_checkpoint_option_order(&matches, has_terminator).unwrap();
        }
        for args in [
            vec!["workspace", "--json", "review"],
            vec!["workspace", "--json", "--"],
            vec!["workspace", "--j", "--"],
        ] {
            let argv = [vec!["coven", "checkpoint", "inspect"], args].concat();
            let has_terminator = argv.contains(&"--");
            let matches = Cli::command().try_get_matches_from(argv).unwrap();
            assert_eq!(
                validate_checkpoint_option_order(&matches, has_terminator)
                    .unwrap_err()
                    .kind(),
                clap::error::ErrorKind::UnknownArgument
            );
        }
    }

    #[test]
    fn task_parser_retains_repeated_options_and_checks_original_grouping() {
        for operands in [
            vec![
                "workspace",
                "title",
                "--owner",
                "missing",
                "--owner",
                "worker",
                "--json",
                "--json",
            ],
            vec!["--json", "workspace", "-1e3"],
            vec!["workspace", "-1.", "--json"],
            vec!["workspace", "title", "--notes=-inf", "--json"],
            vec!["--json", "--", "workspace", "-inf"],
        ] {
            let argv: Vec<std::ffi::OsString> = [vec!["coven", "task", "add"], operands]
                .concat()
                .into_iter()
                .map(Into::into)
                .collect();
            let matches = Cli::command().try_get_matches_from(&argv).unwrap();
            validate_task_option_order(&matches, &argv).unwrap();
        }
        for operands in [
            vec![
                "workspace",
                "--owner",
                "worker",
                "title",
                "--owner",
                "other",
                "--json",
            ],
            vec!["workspace", "title", "--json", "extra", "--json"],
            vec!["workspace", "-inf", "--json"],
            vec!["workspace", "-nan", "--json"],
        ] {
            let argv: Vec<std::ffi::OsString> = [vec!["coven", "task", "add"], operands]
                .concat()
                .into_iter()
                .map(Into::into)
                .collect();
            if let Ok(matches) = Cli::command().try_get_matches_from(&argv) {
                assert!(validate_task_option_order(&matches, &argv).is_err());
            }
        }
        assert!(Cli::try_parse_from(["coven", "task", "add"]).is_err());
        assert!(Cli::try_parse_from(["coven", "task", "assign"]).is_err());
    }

    #[test]
    fn recovery_parser_requires_one_mode_but_defers_pin_policy_to_service() {
        for args in [
            vec!["coven", "state", "recover-tasks"],
            vec![
                "coven",
                "state",
                "recover-tasks",
                "--repair-projection",
                "--abort-import",
            ],
            vec![
                "coven",
                "state",
                "recover-tasks",
                "--resume-import",
                "--repair-projection",
            ],
            vec!["coven", "state", "import-tasks"],
            vec!["coven", "refresh", "--json"],
            vec!["coven", "init", "--json"],
        ] {
            assert!(Cli::try_parse_from(args).is_err());
        }
        for args in [
            vec!["coven", "state", "recover-tasks", "--resume-import"],
            vec![
                "coven",
                "state",
                "recover-tasks",
                "--abort-import",
                "--expect-revision",
                "bad",
            ],
            vec![
                "coven",
                "state",
                "recover-tasks",
                "--repair-projection",
                "--repair-projection",
            ],
            vec!["coven", "state", "inspect"],
            vec!["coven", "state", "inspect", "", "--json", "--json"],
            vec![
                "coven",
                "state",
                "import-tasks",
                "--expect-revision",
                "tasks-missing:v1",
            ],
        ] {
            Cli::try_parse_from(args).unwrap();
        }
    }
}
