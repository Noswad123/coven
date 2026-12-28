//! Opt-in foreground jobs. Process completion is not task verification.
use crate::error::{Error, Result};
use serde_json::{Value, json};
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::time::Duration;

pub mod attempts;

#[cfg(target_os = "linux")]
mod context_input;
#[cfg(target_os = "linux")]
mod control;
#[cfg(target_os = "linux")]
mod history_admission;
#[cfg(target_os = "linux")]
mod implement_review;
#[cfg(target_os = "linux")]
mod lineage;
#[cfg(target_os = "linux")]
mod managed;
#[cfg(target_os = "linux")]
mod managed_process;
mod presentation;
#[cfg(target_os = "linux")]
mod removal;
#[cfg(target_os = "linux")]
mod retirement;
#[cfg(target_os = "linux")]
mod review_changes;
#[cfg(target_os = "linux")]
mod store;
#[cfg(target_os = "linux")]
mod workspace_changes;
pub use presentation::{
    StderrProgress, render_cancel_human, render_children_human, render_human,
    render_lineage_warning, render_list_human, render_migration_human, render_removal_human,
    render_status_human,
};

/// Optional, unauthenticated association data inherited at the CLI run boundary.
pub const JOB_CONTEXT_ENV: &str = "COVEN_JOB_CONTEXT";

#[derive(Clone, Copy, Debug, Default, serde::Serialize, clap::ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum Agent {
    #[default]
    Djinn,
    #[value(name = "opencode")]
    OpenCode,
}

impl Agent {
    fn command(self) -> &'static str {
        match self {
            Self::Djinn => "djinn",
            Self::OpenCode => "opencode",
        }
    }

    fn arguments(self, session: &Path) -> Vec<OsString> {
        match self {
            Self::Djinn => vec![
                "session".into(),
                "run".into(),
                session.as_os_str().to_owned(),
                "--fg".into(),
                "--json".into(),
            ],
            Self::OpenCode => ["run", "--standalone", "--format", "json"]
                .into_iter()
                .map(OsString::from)
                .collect(),
        }
    }

    fn stdout_name(self) -> &'static str {
        match self {
            Self::Djinn => "stdout.json",
            Self::OpenCode => "stdout.ndjson",
        }
    }
}

#[derive(Clone)]
pub enum TaskInput {
    File(PathBuf),
    Inline(String),
}

pub struct RunOptions {
    pub workspace: PathBuf,
    /// Explicit selected data root; library runs never select a global store implicitly.
    pub store_root: PathBuf,
    pub task: TaskInput,
    /// Saved answer data for a fresh job, never a parent/session/authority selection.
    pub from_job: Option<String>,
    pub agent: Agent,
    /// Explicit library/test override; normal CLI calls resolve the agent on PATH.
    pub executable: Option<PathBuf>,
    /// Explicit inherited association data; the library never reads ambient context.
    pub inherited_context: Option<OsString>,
    pub execute: bool,
    pub timeout_seconds: u64,
    pub max_output_bytes: usize,
}

pub struct ManagedRunOptions {
    pub leaf: RunOptions,
    pub coven_executable: PathBuf,
}

pub struct RemoveOptions {
    pub store_root: PathBuf,
    pub attempt_store_root: PathBuf,
    pub job_id: String,
    pub apply: bool,
}

pub fn remove(options: &RemoveOptions) -> Result<Value> {
    #[cfg(target_os = "linux")]
    {
        removal::run(options)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = options;
        Err(Error("jobs_require_linux"))
    }
}

pub struct RunReport {
    pub cli_exit_code: u8,
    pub summary: Value,
    /// Presentation-only content, never injected into the persisted JSON summary.
    pub answer: Option<String>,
    /// Actual physical directory, separate from possibly historical recorded paths.
    pub location: Option<PathBuf>,
}

pub enum Progress {
    Prepared {
        agent: Agent,
        job_directory: PathBuf,
    },
    Started,
    Elapsed(Duration),
    ManagedRoleStarted {
        role: &'static str,
    },
    ManagedRoleFinished {
        role: &'static str,
        status: &'static str,
    },
}

pub fn run(options: &RunOptions) -> Result<RunReport> {
    #[cfg(target_os = "linux")]
    {
        linux::run(options, None)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = options;
        Err(Error("jobs_require_linux"))
    }
}

/// The observer receives custody/timing notifications, never provider content.
pub fn run_with_progress(
    options: &RunOptions,
    observer: &mut dyn FnMut(Progress),
) -> Result<RunReport> {
    #[cfg(target_os = "linux")]
    {
        linux::run(options, Some(observer))
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (options, observer);
        Err(Error("jobs_require_linux"))
    }
}

pub fn run_managed(options: &ManagedRunOptions) -> Result<RunReport> {
    #[cfg(target_os = "linux")]
    {
        managed::run(options, None)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = options;
        Err(Error("jobs_require_linux"))
    }
}

pub fn run_implement_review(options: &ManagedRunOptions) -> Result<RunReport> {
    #[cfg(target_os = "linux")]
    {
        implement_review::run(options, None)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = options;
        Err(Error("jobs_require_linux"))
    }
}

pub fn run_implement_review_with_progress(
    options: &ManagedRunOptions,
    observer: &mut dyn FnMut(Progress),
) -> Result<RunReport> {
    #[cfg(target_os = "linux")]
    {
        implement_review::run(options, Some(observer))
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (options, observer);
        Err(Error("jobs_require_linux"))
    }
}

pub fn run_review(options: &ManagedRunOptions) -> Result<RunReport> {
    #[cfg(target_os = "linux")]
    {
        review_changes::run(options, None)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = options;
        Err(Error("jobs_require_linux"))
    }
}

pub fn run_review_with_progress(
    options: &ManagedRunOptions,
    observer: &mut dyn FnMut(Progress),
) -> Result<RunReport> {
    #[cfg(target_os = "linux")]
    {
        review_changes::run(options, Some(observer))
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (options, observer);
        Err(Error("jobs_require_linux"))
    }
}

pub fn run_managed_with_progress(
    options: &ManagedRunOptions,
    observer: &mut dyn FnMut(Progress),
) -> Result<RunReport> {
    #[cfg(target_os = "linux")]
    {
        managed::run(options, Some(observer))
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (options, observer);
        Err(Error("jobs_require_linux"))
    }
}

/// Read product data only; never resume a process or contact a provider.
pub fn show(job_directory: &Path) -> Result<Value> {
    show_in(&explicit_path_root(job_directory)?, job_directory)
}

fn explicit_path_root(reference: &Path) -> Result<PathBuf> {
    #[cfg(not(target_os = "linux"))]
    {
        let _ = reference;
        Err(Error("jobs_require_linux"))
    }
    #[cfg(target_os = "linux")]
    {
        let parent = reference
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .ok_or(Error("job_store_root_required"))?;
        Ok(if parent.is_absolute() {
            parent.to_path_buf()
        } else {
            std::env::current_dir()?.join(parent)
        })
    }
}

pub fn default_store_root() -> Result<PathBuf> {
    #[cfg(target_os = "linux")]
    {
        store::default_root()
    }
    #[cfg(not(target_os = "linux"))]
    {
        Err(Error("jobs_require_linux"))
    }
}

pub fn show_in(store_root: &Path, reference: &Path) -> Result<Value> {
    #[cfg(target_os = "linux")]
    {
        linux::show_in(store_root, reference)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (store_root, reference);
        Err(Error("jobs_require_linux"))
    }
}

/// Read the record and its locally constructed answer path, without resuming.
/// Missing or unsafe answer data does not invalidate an otherwise readable record.
pub fn show_with_answer(job_directory: &Path) -> Result<RunReport> {
    show_with_answer_in(&explicit_path_root(job_directory)?, job_directory)
}

pub fn show_with_answer_in(store_root: &Path, reference: &Path) -> Result<RunReport> {
    #[cfg(target_os = "linux")]
    {
        linux::show_with_answer_in(store_root, reference)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (store_root, reference);
        Err(Error("jobs_require_linux"))
    }
}

/// Path-only compatibility for central job locations, without ambient context.
/// Legacy-shaped paths, including aliases, require `children_in` with an explicit
/// selected store: a workspace's `.coven/jobs` directory is not a central namespace.
pub fn children(job_directory: &Path) -> Result<Value> {
    #[cfg(target_os = "linux")]
    if job_directory.parent().is_some_and(|parent| {
        parent.file_name() == Some(OsStr::new("jobs"))
            && parent.parent().and_then(Path::file_name) == Some(OsStr::new(".coven"))
    }) {
        return Err(Error("job_store_selection_required"));
    }
    children_in(&explicit_path_root(job_directory)?, job_directory)
}

pub fn children_in(store_root: &Path, reference: &Path) -> Result<Value> {
    #[cfg(target_os = "linux")]
    {
        lineage::inspect(store_root, reference)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (store_root, reference);
        Err(Error("jobs_require_linux"))
    }
}

pub fn list_in(store_root: &Path, limit: usize) -> Result<Value> {
    #[cfg(target_os = "linux")]
    {
        store::JobStore::from_root(store_root)?.list(limit)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (store_root, limit);
        Err(Error("jobs_require_linux"))
    }
}

/// Probe the actual owner separately from the retained record; never inject into show.
pub fn status_in(store_root: &Path, id: &str) -> Result<Value> {
    #[cfg(target_os = "linux")]
    {
        control::status(
            &store::JobStore::from_root(store_root)?,
            id,
            Duration::from_secs(1),
        )
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (store_root, id);
        Err(Error("jobs_require_linux"))
    }
}

/// Request cancellation from the owning runtime, never by a recorded PID.
pub fn cancel_in(store_root: &Path, id: &str) -> Result<Value> {
    #[cfg(target_os = "linux")]
    {
        control::cancel(
            &store::JobStore::from_root(store_root)?,
            id,
            Duration::from_secs(1),
        )
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (store_root, id);
        Err(Error("jobs_require_linux"))
    }
}

pub fn migrate_in(store_root: &Path, workspace: &Path, dry_run: bool) -> Result<Value> {
    #[cfg(target_os = "linux")]
    {
        store::JobStore::from_root(store_root)?.migrate(workspace, dry_run)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (store_root, workspace, dry_run);
        Err(Error("jobs_require_linux"))
    }
}

/// Explicit interactive editor action, never used by run/list/show/children.
pub fn open_in(store_root: &Path, id: &str) -> Result<u8> {
    #[cfg(target_os = "linux")]
    {
        linux::open_in(store_root, id)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (store_root, id);
        Err(Error("jobs_require_linux"))
    }
}

const LINE_LIMIT: usize = 256 * 1024;
const ANSWER_LIMIT: usize = 1024 * 1024;
const PROTOCOL_PIN: &str = "ea6132668942ba9e49bbe2a9253a934e8f1c7c56";
const DJINN_JSON_LIMIT: usize = 256 * 1024;

/// Candidate ordering is independent of filesystem access and process ENV.
fn path_candidate(
    path: Option<&OsStr>,
    agent: Agent,
    mut resolve: impl FnMut(&Path) -> Option<PathBuf>,
) -> Option<PathBuf> {
    std::env::split_paths(path?).find_map(|directory| resolve(&directory.join(agent.command())))
}

#[derive(Debug)]
struct DjinnCompletion {
    session_id: String,
    model: String,
}

/// Decode one whole JSON value, never scan mixed logs or follow returned paths.
fn decode_djinn(stdout: &[u8], session: &Path) -> Result<DjinnCompletion> {
    if stdout.len() > DJINN_JSON_LIMIT {
        return Err(Error("djinn_json_limit"));
    }
    std::str::from_utf8(stdout).map_err(|_| Error("djinn_invalid_utf8"))?;
    let value = crate::strict_json::decode(stdout).map_err(|_| Error("djinn_invalid_json"))?;
    if value.get("status").and_then(Value::as_str) != Some("completed") {
        return Err(Error("djinn_status_not_completed"));
    }
    let bounded_string = |key: &str| -> Result<String> {
        let text = value
            .get(key)
            .and_then(Value::as_str)
            .ok_or(Error("djinn_invalid_metadata"))?;
        if text.trim().is_empty() || text.len() > 1024 {
            return Err(Error("djinn_invalid_metadata"));
        }
        Ok(text.to_owned())
    };
    let session_id = bounded_string("session_id")?;
    let model = bounded_string("model")?;
    for (key, expected) in [
        ("session_dir", session.to_path_buf()),
        ("summary_path", session.join("summary.md")),
        ("request_path", session.join("request.md")),
    ] {
        let expected = expected
            .to_str()
            .ok_or(Error("djinn_invalid_session_path"))?;
        if value.get(key).and_then(Value::as_str) != Some(expected) {
            return Err(Error("djinn_conflicting_paths"));
        }
    }
    for key in ["turn_dir", "response_path"] {
        if value.get(key) != Some(&Value::Null) {
            return Err(Error("djinn_unsupported_turn_projection"));
        }
    }
    Ok(DjinnCompletion { session_id, model })
}

#[derive(Default, Debug)]
struct Protocol {
    answer: String,
    session_id: Option<String>,
    model: Option<String>,
    errors: Vec<&'static str>,
    complete: bool,
    backend_error: bool,
    answer_truncated: bool,
    events: usize,
    unknown_events: usize,
}

impl Protocol {
    fn error(&mut self, code: &'static str) {
        if !self.errors.contains(&code) {
            self.errors.push(code);
        }
    }

    fn valid(&self) -> bool {
        self.complete && self.errors.is_empty() && !self.backend_error
    }
}

/// Only newline-terminated records are evidence. Unknown events remain in the
/// raw capture, but have no completion or success semantics.
fn parse_protocol(stdout: &[u8]) -> Protocol {
    let mut parsed = Protocol {
        complete: stdout.is_empty() || stdout.ends_with(b"\n"),
        ..Protocol::default()
    };
    if !parsed.complete {
        parsed.error("unterminated_line");
    }
    for line in stdout.split_inclusive(|byte| *byte == b'\n') {
        if !line.ends_with(b"\n") {
            break;
        }
        let line = &line[..line.len() - 1];
        if line.len() > LINE_LIMIT {
            parsed.error("line_limit");
            continue;
        }
        if std::str::from_utf8(line).is_err() {
            parsed.error("invalid_utf8");
            continue;
        }
        let Ok(event) = crate::strict_json::decode(line) else {
            parsed.error("invalid_json");
            continue;
        };
        let Some(kind) = event.get("type").and_then(Value::as_str) else {
            parsed.error("invalid_event_type");
            continue;
        };
        parsed.events += 1;
        if let Some(session) = event.get("sessionID") {
            match session.as_str() {
                Some("") => {}
                Some(id) => match &parsed.session_id {
                    Some(previous) if previous != id => parsed.error("conflicting_session_id"),
                    None => parsed.session_id = Some(id.to_owned()),
                    _ => {}
                },
                None => parsed.error("invalid_session_id"),
            }
        }
        match kind {
            "text" => {
                let part = &event["part"];
                let Some(text) = part.get("text").and_then(Value::as_str) else {
                    parsed.error("invalid_text_part");
                    continue;
                };
                if part.get("type").and_then(Value::as_str) != Some("text") {
                    parsed.error("invalid_text_part");
                    continue;
                }
                if parsed.answer_truncated {
                    continue;
                }
                let remaining = ANSWER_LIMIT - parsed.answer.len();
                let mut end = text.len().min(remaining);
                while !text.is_char_boundary(end) {
                    end -= 1;
                }
                parsed.answer.push_str(&text[..end]);
                if end < text.len() {
                    parsed.answer_truncated = true;
                    parsed.error("answer_limit");
                }
            }
            "error" => parsed.backend_error = true,
            "step_start" | "step_finish" | "tool_use" | "retry" | "background_wait"
            | "reasoning" => {}
            _ => parsed.unknown_events += 1,
        }
    }
    parsed
}

#[cfg(target_os = "linux")]
mod linux {
    use super::*;
    use crate::job_process::{self, Request, Status, TransportProgress};
    use sha2::{Digest, Sha256};
    use std::ffi::CString;
    use std::fs::{self, DirBuilder, File, OpenOptions};
    use std::io::{Read, Write};
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    const PROMPT_LIMIT: usize = 64 * 1024;

    fn canonical_executable(path: &Path) -> Option<PathBuf> {
        let canonical = fs::canonicalize(path).ok()?;
        let metadata = fs::metadata(&canonical).ok()?;
        if !metadata.is_file() || metadata.mode() & 0o111 == 0 {
            return None;
        }
        let name = CString::new(canonical.as_os_str().as_bytes()).ok()?;
        // Match executable access for the current effective identity, not just
        // the existence of an execute bit belonging to another user.
        let accessible =
            unsafe { libc::faccessat(libc::AT_FDCWD, name.as_ptr(), libc::X_OK, libc::AT_EACCESS) }
                == 0;
        accessible.then_some(canonical)
    }

    fn resolve_executable(options: &RunOptions) -> Result<PathBuf> {
        if let Some(path) = &options.executable {
            if !path.is_absolute() {
                return Err(Error("job_executable_must_be_absolute"));
            }
            return canonical_executable(path)
                .ok_or(Error("job_executable_not_regular_executable"));
        }
        let path = std::env::var_os("PATH");
        path_candidate(path.as_deref(), options.agent, canonical_executable)
            .ok_or(Error("job_agent_not_found_on_path"))
    }

    fn directory_identity(path: &Path) -> Result<(u64, u64)> {
        let metadata = fs::symlink_metadata(path)?;
        if !metadata.is_dir() || metadata.file_type().is_symlink() {
            return Err(Error("djinn_session_parent_redirected"));
        }
        Ok((metadata.dev(), metadata.ino()))
    }

    fn djinn_protocol(
        stdout: &[u8],
        session: &Path,
        parents: &[(PathBuf, (u64, u64))],
    ) -> Protocol {
        let mut protocol = Protocol::default();
        let completion = match decode_djinn(stdout, session) {
            Ok(completion) => completion,
            Err(error) => {
                protocol.error(error.code());
                return protocol;
            }
        };
        protocol.complete = true;
        protocol.events = 1;
        protocol.session_id = Some(completion.session_id);
        protocol.model = Some(completion.model);
        for (path, expected) in parents {
            if directory_identity(path).ok().as_ref() != Some(expected) {
                protocol.error("djinn_session_parent_redirected");
                return protocol;
            }
        }
        // This path is locally constructed, never selected from child metadata.
        match read_regular(&session.join("summary.md"), ANSWER_LIMIT) {
            Ok(bytes) => match String::from_utf8(bytes) {
                Ok(answer) => protocol.answer = answer,
                Err(_) => protocol.error("djinn_answer_not_utf8"),
            },
            Err(_) => protocol.error("djinn_answer_unavailable_or_limit"),
        }
        protocol
    }

    pub(super) fn now() -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs()
    }

    fn read_regular(path: &Path, limit: usize) -> Result<Vec<u8>> {
        // NOFOLLOW refuses final symlinks; NONBLOCK prevents a FIFO open hanging
        // before the descriptor's type can be checked.
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
            .open(path)
            .map_err(|_| Error("job_input_unavailable"))?;
        let metadata = file.metadata()?;
        if !metadata.is_file() || metadata.len() > limit as u64 {
            return Err(Error("job_input_type_or_size"));
        }
        let mut bytes = Vec::new();
        file.take(limit as u64 + 1).read_to_end(&mut bytes)?;
        if bytes.len() > limit {
            return Err(Error("job_input_type_or_size"));
        }
        Ok(bytes)
    }

    fn read_prompt(path: &Path) -> Result<Vec<u8>> {
        let input_error = |error: std::io::Error| {
            Error(match error.raw_os_error() {
                Some(libc::ELOOP) => "job_prompt_file_symlink_not_allowed",
                _ => match error.kind() {
                    std::io::ErrorKind::NotFound => "job_prompt_file_not_found",
                    std::io::ErrorKind::PermissionDenied => "job_prompt_file_permission_denied",
                    _ => "job_prompt_file_unavailable",
                },
            })
        };
        // Keep final-symlink refusal and nonblocking FIFO opens before type checks.
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
            .open(path)
            .map_err(input_error)?;
        let metadata = file.metadata().map_err(input_error)?;
        if !metadata.is_file() {
            return Err(Error("job_prompt_file_not_regular"));
        }
        if metadata.len() > PROMPT_LIMIT as u64 {
            return Err(Error("job_prompt_file_too_large"));
        }
        let mut bytes = Vec::new();
        file.take(PROMPT_LIMIT as u64 + 1)
            .read_to_end(&mut bytes)
            .map_err(input_error)?;
        if bytes.len() > PROMPT_LIMIT {
            return Err(Error("job_prompt_file_too_large"));
        }
        Ok(bytes)
    }

    fn read_task(task: &TaskInput) -> Result<Vec<u8>> {
        let bytes = match task {
            TaskInput::File(path) => read_prompt(path)?,
            TaskInput::Inline(text) => {
                if text.len() > PROMPT_LIMIT {
                    return Err(Error("job_inline_prompt_too_large"));
                }
                text.as_bytes().to_vec()
            }
        };
        let text = std::str::from_utf8(&bytes).map_err(|_| Error("job_prompt_not_utf8"))?;
        if text.trim().is_empty() {
            return Err(Error("job_prompt_blank"));
        }
        Ok(bytes)
    }

    pub(super) fn write_new(path: &Path, bytes: &[u8]) -> Result<()> {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(path)?;
        // Explicit permissions also cover unusually permissive inherited ACLs.
        file.set_permissions(fs::Permissions::from_mode(0o600))?;
        file.write_all(bytes)?;
        file.sync_all()?;
        Ok(())
    }

    pub(super) fn sync_dir(path: &Path) -> Result<()> {
        File::open(path)?.sync_all()?;
        Ok(())
    }

    fn warnings() -> Value {
        json!({
            "provider": "the selected executable may invoke a configured provider",
            "network": "network access is not restricted",
            "credentials": "the child inherits the environment and may access credentials",
            "workspace_writes": "the child may modify workspace and other accessible files",
            "not_sandbox": "this is not a sandbox",
            "unverified_task": "process completion does not verify the requested task",
            "agent_configuration": "the child intentionally loads its ordinary configuration, instructions and tools",
            "djinn_permissions": "Djinn --json has no interactive permission gate; it does not auto-approve tools",
            "native_session_files": "Coven capture limits do not bound files written by the agent, including native session files"
        })
    }

    pub(super) struct Prepared {
        pub workspace: PathBuf,
        pub store_root: PathBuf,
        pub prompt: Vec<u8>,
        pub summary: Value,
        pub lineage_plan: lineage::Plan,
        pub input_context: Option<context_input::Snapshot>,
    }

    pub(super) fn prepare(options: &RunOptions) -> Result<Prepared> {
        if !(1..=3600).contains(&options.timeout_seconds)
            || !(1024..=16 * 1024 * 1024).contains(&options.max_output_bytes)
        {
            return Err(Error("invalid_job_limits"));
        }
        let workspace =
            fs::canonicalize(&options.workspace).map_err(|_| Error("job_workspace_unavailable"))?;
        if !workspace.is_dir() {
            return Err(Error("job_workspace_not_directory"));
        }
        let executable = resolve_executable(options)?;
        if workspace.to_str().is_none()
            || executable.to_str().is_none()
            || options
                .executable
                .as_ref()
                .is_some_and(|path| path.to_str().is_none())
        {
            return Err(Error::non_unicode_operand());
        }
        let identity = fs::metadata(&executable)?;
        if !identity.is_file() || identity.mode() & 0o111 == 0 {
            return Err(Error("job_executable_not_regular_executable"));
        }
        let prompt = read_task(&options.task)?;
        let selected_store = store::JobStore::from_root(&options.store_root)?;
        let store_root = selected_store.root().to_path_buf();
        if store_root.to_str().is_none() {
            return Err(Error::non_unicode_operand());
        }
        let input_context = options
            .from_job
            .as_deref()
            .map(|id| context_input::prepare(&selected_store, id, &prompt))
            .transpose()?;
        let prompt = match &input_context {
            Some(snapshot) => snapshot.effective_prompt.clone(),
            None => prompt,
        };
        let lineage_plan = lineage::prepare(
            &store_root,
            &workspace,
            options.inherited_context.as_deref(),
        );
        let digest = format!("{:x}", Sha256::digest(&prompt));
        let preview_arguments = options.agent.arguments(Path::new("<new-job-session>"));
        let mut summary = json!({
            "schema_version": 1,
            "agent": options.agent,
            "status": "preflight",
            "execute": options.execute,
            "dry_run": !options.execute,
            "workspace": workspace,
            "job_store": store_root,
            "cwd": workspace,
            "executable": executable,
            "executable_requested": options.executable,
            "executable_resolution": if options.executable.is_some() { "explicit_library_override" } else { "PATH" },
            "executable_identity": {
                "device": identity.dev(), "inode": identity.ino(),
                "bytes": identity.len(), "mode": identity.mode(),
                "uid": identity.uid(), "mtime_seconds": identity.mtime(),
                "mtime_nanoseconds": identity.mtime_nsec(),
                "authority": "metadata_only_not_attestation"
            },
            "args": preview_arguments.iter().map(|arg| arg.to_string_lossy()).collect::<Vec<_>>(),
            "environment": "inherited",
            "stdin": match options.agent { Agent::Djinn => "closed", Agent::OpenCode => "prompt_bytes_then_eof" },
            "input": match options.agent { Agent::Djinn => "file", Agent::OpenCode => "stdin" },
            "prompt_input": match options.agent { Agent::Djinn => "<new-job-session>/request.md", Agent::OpenCode => "stdin" },
            "limits": {
                "timeout_seconds": options.timeout_seconds,
                "max_output_bytes": options.max_output_bytes,
                "prompt_bytes": PROMPT_LIMIT,
                "answer_bytes": ANSWER_LIMIT
            },
            "prompt": {"sha256": digest, "bytes": prompt.len()},
            "created_at_unix_seconds": now(),
            "task_verification": "not_performed",
            "server_cleanup_confirmed": false,
            "remote_cancellation_confirmed": false,
            "warnings": warnings()
        });
        summary["lineage"] = lineage::preview(&lineage_plan);
        if matches!(&options.task, TaskInput::Inline(_)) {
            summary["task_input"] = json!({"kind":"inline", "command_line_visible":true});
        }
        if let Some(snapshot) = &input_context {
            summary["input_context"] = snapshot.metadata.clone();
        }
        match options.agent {
            Agent::Djinn => {
                summary["adapter"] = json!("djinn-folder-session-v1");
                summary["limits"]["protocol_json_bytes"] = json!(DJINN_JSON_LIMIT);
                summary["source_contract"] = json!({
                    "repository": "djinn",
                    "paths": [
                        "crates/djinn-cli/src/commands/agent_ask.rs",
                        "crates/djinn-cli/src/session/reference.rs",
                        "crates/djinn-cli/src/session/manifest.rs",
                        "crates/djinn-cli/src/session/projection.rs",
                        "crates/djinn-cli/src/util/prompt.rs"
                    ]
                });
            }
            Agent::OpenCode => {
                summary["adapter"] = json!("opencode-ndjson-v1");
                summary["limits"]["protocol_line_bytes"] = json!(LINE_LIMIT);
                summary["protocol_source_pin"] = json!(PROTOCOL_PIN);
            }
        }
        Ok(Prepared {
            workspace,
            store_root,
            prompt,
            summary,
            lineage_plan,
            input_context,
        })
    }

    pub(super) fn allocate(store_root: &Path) -> Result<PathBuf> {
        store::JobStore::from_root(store_root)?.allocate()
    }

    fn publication_history(summary: &Value) -> Result<Option<history_admission::HistoryLease>> {
        // Attempt publication is covered by its caller's outer admission lease.
        if summary["contract"] == "coven.attempt.v1" {
            return Ok(None);
        }
        if let Some(root) = summary["job_store"].as_str() {
            store::JobStore::from_root(Path::new(root))?
                .history_shared(std::time::Instant::now() + Duration::from_secs(5), &|| {
                    false
                })
        } else {
            Ok(None)
        }
    }

    pub(super) fn publish_initial(directory: &Path, summary: &Value) -> Result<()> {
        let _history = publication_history(summary)?;
        let initial = serde_json::to_vec_pretty(summary)?;
        write_new(&directory.join("running.json"), &initial)?;
        fs::hard_link(
            directory.join("running.json"),
            directory.join("result.json"),
        )?;
        sync_dir(directory)
    }

    pub(super) fn run(
        options: &RunOptions,
        observer: Option<&mut dyn FnMut(Progress)>,
    ) -> Result<RunReport> {
        let Prepared {
            workspace,
            store_root,
            prompt,
            mut summary,
            lineage_plan,
            input_context,
        } = prepare(options)?;
        if !options.execute {
            return Ok(RunReport {
                cli_exit_code: 0,
                summary,
                answer: None,
                location: None,
            });
        }

        let executable = PathBuf::from(
            summary["executable"]
                .as_str()
                .ok_or(Error("job_executable_unavailable"))?,
        );
        let directory = allocate(&store_root)?;
        let session = directory.join("session");
        let mut session_parents = Vec::new();
        if matches!(options.agent, Agent::Djinn) {
            // The owned fresh folder has no session ID, history, promotion or UI
            // binding. A native run creates a session rather than resuming one.
            DirBuilder::new().mode(0o700).create(&session)?;
            fs::set_permissions(&session, fs::Permissions::from_mode(0o700))?;
            write_new(&session.join("request.md"), &prompt)?;
            let workspace_string = workspace.to_str().ok_or(Error::non_unicode_operand())?;
            // Djinn trims decoded manifest strings. A trailing `/.` preserves
            // whitespace in the actual directory name while resolving to the
            // exact selected workspace, rather than a similarly named sibling.
            let manifest_workspace = format!("{workspace_string}/.");
            let manifest = format!(
                "workspace = {}\n",
                serde_json::to_string(&manifest_workspace)?
            );
            write_new(&session.join("djinn.toml"), manifest.as_bytes())?;
            sync_dir(&session)?;
            for parent in session.ancestors() {
                session_parents.push((parent.to_path_buf(), directory_identity(parent)?));
                if parent == store_root.as_path() {
                    break;
                }
            }
        }
        let arguments = options.agent.arguments(&session);
        summary["args"] = json!(
            arguments
                .iter()
                .map(|arg| arg.to_string_lossy())
                .collect::<Vec<_>>()
        );
        summary["job_directory"] = json!(directory);
        summary["artifacts"] = json!({
            "prompt": directory.join("prompt.txt"),
            "initial_record": directory.join("running.json"),
            "result": directory.join("result.json"),
            "stdout": directory.join(options.agent.stdout_name()),
            "stderr": directory.join("stderr.log"),
            "answer": directory.join("answer.txt")
        });
        if matches!(options.agent, Agent::Djinn) {
            summary["prompt_input"] = json!(session.join("request.md"));
            summary["artifacts"]["session"] = json!(session);
            summary["artifacts"]["session_request"] = json!(session.join("request.md"));
            summary["artifacts"]["session_manifest"] = json!(session.join("djinn.toml"));
            summary["artifacts"]["session_summary"] = json!(session.join("summary.md"));
        }
        write_new(&directory.join("prompt.txt"), &prompt)?;
        if let Some(snapshot) = &input_context {
            context_input::persist(snapshot, &directory)?;
            summary["artifacts"]["task"] = json!(directory.join("task.txt"));
            summary["artifacts"]["context_answer"] = json!(directory.join("context.answer.txt"));
        }
        let lineage::Registration {
            record,
            outgoing_context,
        } = lineage::register(&lineage_plan, &directory);
        summary["lineage"] = record;
        summary["status"] = json!("running");
        summary["started_at_unix_seconds"] = json!(now());
        summary["attempts"] = json!(1);
        // Declaration order keeps the owner alive through persistence, but drops
        // its listener before releasing/restoring the process-wide signal lease.
        let lease =
            job_process::acquire_signal_lease().ok_or(Error("job_signal_lease_unavailable"))?;
        let job_id = directory
            .file_name()
            .and_then(OsStr::to_str)
            .ok_or(Error("job_id_invalid"))?;
        let resolved = store::JobStore::from_root(&store_root)?.open_job(job_id)?;
        let mut owner = control::Owner::bind(resolved.directory, job_id)?;
        summary["control"] = owner.registration();
        publish_initial(&directory, &summary)?;
        owner.ready();

        // This is the only spawn boundary. No retries, fallback, or resume.
        let request = Request {
            executable,
            arguments,
            job_context: outgoing_context,
            cwd: workspace,
            prompt: match options.agent {
                Agent::Djinn => Vec::new(),
                Agent::OpenCode => prompt,
            },
            timeout: Duration::from_secs(options.timeout_seconds),
            max_output_bytes: options.max_output_bytes,
        };
        let outcome = match observer {
            Some(observer) => {
                observer(Progress::Prepared {
                    agent: options.agent,
                    job_directory: directory.clone(),
                });
                job_process::run_with_progress(
                    &request,
                    &lease,
                    &mut |progress| {
                        observer(match progress {
                            TransportProgress::Started => Progress::Started,
                            TransportProgress::Elapsed(elapsed) => Progress::Elapsed(elapsed),
                        });
                    },
                    &mut |stopping| owner.poll(stopping),
                )
            }
            None => job_process::run(&request, &lease, &mut |stopping| owner.poll(stopping)),
        };
        // The transport's final active poll has closed the process decision.
        // Later requests receive a finalizing receipt, never a retroactive cancel.
        owner.begin_finalizing();
        let _ = owner.poll(false);
        // Defensively bound retained output even if a transport violates its cap.
        let stdout_end = outcome.stdout.len().min(options.max_output_bytes);
        let stderr_end = outcome
            .stderr
            .len()
            .min(options.max_output_bytes - stdout_end);
        let stdout = &outcome.stdout[..stdout_end];
        let stderr = &outcome.stderr[..stderr_end];
        let retained_complete =
            stdout_end == outcome.stdout.len() && stderr_end == outcome.stderr.len();
        let protocol = match options.agent {
            Agent::Djinn => djinn_protocol(stdout, &session, &session_parents),
            Agent::OpenCode => parse_protocol(stdout),
        };
        let _ = owner.poll(false);
        write_new(&directory.join(options.agent.stdout_name()), stdout)?;
        let _ = owner.poll(false);
        write_new(&directory.join("stderr.log"), stderr)?;
        let _ = owner.poll(false);
        write_new(&directory.join("answer.txt"), protocol.answer.as_bytes())?;
        let _ = owner.poll(false);
        let process_succeeded = matches!(outcome.status, Status::Exited)
            && outcome.exit_code == Some(0)
            && outcome.child_reaped;
        let output_complete = outcome.output_complete && retained_complete;
        let answer_available = !protocol.answer.trim().is_empty();
        let accepted = process_succeeded && output_complete && protocol.valid() && answer_available;
        summary["status"] = json!(if accepted {
            "process_succeeded"
        } else {
            "not_completed"
        });
        summary["finished_at_unix_seconds"] = json!(now());
        summary["process"] = json!({
            "outcome": outcome.status, "exit_code": outcome.exit_code,
            "process_succeeded": process_succeeded,
            "child_reaped": outcome.child_reaped,
            "local_group_absent": outcome.local_group_absent,
            "server_cleanup_confirmed": false,
            "remote_cancellation_confirmed": false
        });
        summary["output"] = json!({
            "complete": output_complete,
            "transport_complete": outcome.output_complete,
            "retained_complete": retained_complete,
            "stdout_bytes": stdout.len(), "stderr_bytes": stderr.len()
        });
        summary["protocol"] = json!({
            "valid": protocol.valid(), "complete": protocol.complete,
            "errors": protocol.errors, "backend_error": protocol.backend_error,
            "session_id": protocol.session_id,
            "model": protocol.model,
            "events": protocol.events, "unknown_events": protocol.unknown_events,
            "final_event_required": false
        });
        summary["answer"] = json!({
            "available": answer_available, "bytes": protocol.answer.len(),
            "truncated": protocol.answer_truncated,
            "partial": !accepted
        });
        summary["cli_exit_code"] = json!(if accepted { 0 } else { 1 });
        let _ = owner.poll(false);
        persist_final(&directory, &summary)?;
        let _ = owner.poll(false);
        Ok(RunReport {
            cli_exit_code: if accepted { 0 } else { 1 },
            summary,
            answer: Some(protocol.answer),
            location: Some(directory),
        })
    }

    pub(super) fn persist_final(directory: &Path, summary: &Value) -> Result<()> {
        let _history = publication_history(summary)?;
        let persist = || -> Result<()> {
            write_new(
                &directory.join("result.pending"),
                &serde_json::to_vec_pretty(summary)?,
            )?;
            sync_dir(directory)?;
            fs::rename(
                directory.join("result.pending"),
                directory.join("result.json"),
            )?;
            sync_dir(directory)
        };
        if persist().is_err() {
            // Keep the immutable initial record even if rollback itself encounters
            // an I/O failure. Never retry the provider after a persistence failure.
            if fs::hard_link(
                directory.join("running.json"),
                directory.join("result.rollback"),
            )
            .is_ok()
            {
                let _ = fs::rename(
                    directory.join("result.rollback"),
                    directory.join("result.json"),
                );
                let _ = sync_dir(directory);
            }
            return Err(Error("job_final_persist_failed"));
        }
        Ok(())
    }

    fn stored_summary(directory: &File) -> Result<Value> {
        let bytes = store::read_file(directory, "result.json", 1024 * 1024)?;
        let value = crate::strict_json::decode(&bytes)?;
        if value.get("schema_version").and_then(Value::as_u64) != Some(1)
            || value.get("task_verification").and_then(Value::as_str) != Some("not_performed")
        {
            return Err(Error("job_record_invalid"));
        }
        Ok(value)
    }

    pub(super) fn show_in(store_root: &Path, reference: &Path) -> Result<Value> {
        let resolved = store::JobStore::from_root(store_root)?.resolve(reference)?;
        stored_summary(&resolved.directory)
    }

    pub(super) fn show_with_answer_in(store_root: &Path, reference: &Path) -> Result<RunReport> {
        let resolved = store::JobStore::from_root(store_root)?.resolve(reference)?;
        let summary = stored_summary(&resolved.directory)?;
        let answer = store::read_file(&resolved.directory, "answer.txt", ANSWER_LIMIT)
            .ok()
            .and_then(|bytes| String::from_utf8(bytes).ok());
        Ok(RunReport {
            cli_exit_code: 0,
            summary,
            answer,
            location: Some(resolved.location),
        })
    }

    pub(super) fn open_in(store_root: &Path, id: &str) -> Result<u8> {
        let resolved = store::JobStore::from_root(store_root)?.open_job(id)?;
        // Resolve relative/empty PATH entries against the invocation cwd before
        // assigning the editor's cwd. Never discover an executable in the job dir.
        let path = std::env::var_os("PATH").ok_or(Error("job_editor_not_found_on_path"))?;
        let editor = std::env::split_paths(&path)
            .find_map(|directory| canonical_executable(&directory.join("nvim")))
            .ok_or(Error("job_editor_not_found_on_path"))?;
        let status = std::process::Command::new(editor)
            .arg("--")
            .arg(&resolved.location)
            .current_dir(&resolved.location)
            .status()
            .map_err(|_| Error("job_editor_failed"))?;
        Ok(status
            .code()
            .and_then(|code| u8::try_from(code).ok())
            .unwrap_or(1))
    }

    #[cfg(test)]
    mod task_tests {
        use super::*;

        #[test]
        fn inline_task_preserves_literal_utf8_whitespace_and_shell_metacharacters() {
            let literal = "  quoted \" ' $HOME $(never-run) `never-run` ; \\ \n\r\t\u{1f980}  ";
            let task = TaskInput::Inline(literal.into());
            assert_eq!(read_task(&task).unwrap(), literal.as_bytes());
            assert_eq!(read_task(&task.clone()).unwrap(), literal.as_bytes());
            for blank in ["", " \t\r\n", "\u{2003}"] {
                assert_eq!(
                    read_task(&TaskInput::Inline(blank.into()))
                        .unwrap_err()
                        .code(),
                    "job_prompt_blank"
                );
            }
        }

        #[test]
        fn inline_task_limit_counts_utf8_bytes_not_characters() {
            let exact = "\u{e9}".repeat(PROMPT_LIMIT / 2);
            assert_eq!(
                read_task(&TaskInput::Inline(exact.clone())).unwrap().len(),
                PROMPT_LIMIT
            );
            assert_eq!(
                read_task(&TaskInput::Inline(format!("{exact}x")))
                    .unwrap_err()
                    .code(),
                "job_inline_prompt_too_large"
            );
        }

        #[test]
        fn inline_preparation_is_hash_only_metadata_without_staged_files_or_control() {
            let temp = tempfile::Builder::new()
                .prefix("coven-inline-prepare-")
                .tempdir_in(std::env::var_os("TMPDIR").expect("QA must supply disk-backed TMPDIR"))
                .unwrap();
            let store_root = temp.path().join("data/coven/jobs");
            let literal = "INLINE_PRIVATE_PAYLOAD_NEVER_METADATA\n$HOME ' \" \u{1f980}\n";
            let prepared = prepare(&RunOptions {
                workspace: temp.path().into(),
                store_root: store_root.clone(),
                task: TaskInput::Inline(literal.into()),
                from_job: None,
                agent: Agent::OpenCode,
                executable: Some(std::env::current_exe().unwrap()),
                inherited_context: None,
                execute: false,
                timeout_seconds: 600,
                max_output_bytes: 4096,
            })
            .unwrap();
            assert_eq!(prepared.prompt, literal.as_bytes());
            assert_eq!(prepared.summary["prompt"]["bytes"], literal.len());
            assert_eq!(
                prepared.summary["prompt"]["sha256"],
                format!("{:x}", Sha256::digest(literal.as_bytes()))
            );
            assert_eq!(
                prepared.summary["task_input"],
                json!({"kind":"inline", "command_line_visible":true})
            );
            assert!(
                !prepared
                    .summary
                    .to_string()
                    .contains("INLINE_PRIVATE_PAYLOAD_NEVER_METADATA")
            );
            assert!(prepared.summary.get("control").is_none());
            assert!(prepared.summary.get("artifacts").is_none());
            assert!(!store_root.exists());
            assert!(!temp.path().join("prompt.txt").exists());
            assert!(!temp.path().join(".coven").exists());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "linux")]
    #[test]
    fn legacy_children_wrapper_requires_explicit_store_before_path_access() {
        for reference in [
            "/nonexistent-coven-legacy-workspace/.coven/jobs/job-parent",
            ".coven/jobs/job-parent",
            "workspace/.coven/jobs/job-parent",
            "../workspace/.coven/jobs/job-parent/",
        ] {
            assert_eq!(
                children(Path::new(reference)).unwrap_err().code(),
                "job_store_selection_required"
            );
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn legacy_children_wrapper_neither_opens_nor_enumerates_records_or_aliases() {
        use std::ffi::CString;
        use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
        use std::os::unix::ffi::OsStrExt;
        use std::os::unix::fs::{DirBuilderExt, symlink};

        let fixture = tempfile::Builder::new()
            .prefix("coven-legacy-children-")
            .tempdir_in(std::env::var_os("TMPDIR").expect("QA must supply disk-backed TMPDIR"))
            .unwrap();
        let legacy = fixture.path().join("workspace/.coven/jobs");
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&legacy)
            .unwrap();
        let parent = legacy.join("job-parent");
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&parent)
            .unwrap();
        let original = br#"{"private_test_data":"must not be inspected"}"#;
        std::fs::write(parent.join("running.json"), original).unwrap();
        std::fs::write(parent.join("result.json"), original).unwrap();
        let alias = legacy.join("job-alias");
        symlink(
            fixture.path().join("unselected-central/jobs/job-parent"),
            &alias,
        )
        .unwrap();

        let raw_fd = unsafe { libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC) };
        assert!(raw_fd >= 0);
        let watch = unsafe { OwnedFd::from_raw_fd(raw_fd) };
        let name = CString::new(legacy.as_os_str().as_bytes()).unwrap();
        let mask = libc::IN_OPEN
            | libc::IN_ACCESS
            | libc::IN_CREATE
            | libc::IN_DELETE
            | libc::IN_MOVED_FROM
            | libc::IN_MOVED_TO
            | libc::IN_ATTRIB;
        assert!(unsafe { libc::inotify_add_watch(watch.as_raw_fd(), name.as_ptr(), mask) } >= 0);
        for reference in [&parent, &alias] {
            assert_eq!(
                children(reference).unwrap_err().code(),
                "job_store_selection_required"
            );
        }
        let mut events = [0u8; 4096];
        let count =
            unsafe { libc::read(watch.as_raw_fd(), events.as_mut_ptr().cast(), events.len()) };
        let error = std::io::Error::last_os_error();
        assert_eq!(
            count, -1,
            "legacy namespace must not be opened or enumerated"
        );
        assert_eq!(error.kind(), std::io::ErrorKind::WouldBlock);
        assert_eq!(
            std::fs::read(parent.join("running.json")).unwrap(),
            original
        );
        assert_eq!(std::fs::read(parent.join("result.json")).unwrap(), original);
        assert_eq!(
            std::fs::read_link(alias).unwrap(),
            fixture.path().join("unselected-central/jobs/job-parent")
        );
    }

    fn parse(events: &[Value]) -> Protocol {
        let mut bytes = Vec::new();
        for event in events {
            bytes.extend(serde_json::to_vec(event).unwrap());
            bytes.push(b'\n');
        }
        parse_protocol(&bytes)
    }

    fn text(value: &str) -> Value {
        json!({"type": "text", "sessionID": "session-one", "part": {"type": "text", "text": value}})
    }

    #[test]
    fn text_suffixes_are_concatenated_not_replaced() {
        let result = parse(&[text("hello"), text(" world")]);
        assert_eq!(result.answer, "hello world");
        assert!(result.valid());
    }

    #[test]
    fn multiple_steps_have_no_final_event_requirement() {
        let result = parse(&[
            json!({"type": "step_start"}),
            text("first"),
            json!({"type": "step_finish"}),
            json!({"type": "step_start"}),
            text("second"),
            json!({"type": "step_finish"}),
        ]);
        assert_eq!(result.answer, "firstsecond");
        assert!(result.valid());
    }

    #[test]
    fn retry_and_tool_errors_are_not_terminal_backend_errors() {
        let result = parse(&[
            json!({"type": "retry", "error": {"message": "retrying"}}),
            json!({"type": "tool_use", "part": {"state": {"status": "error"}}}),
            text("recovered"),
        ]);
        assert!(result.valid());
        assert!(!result.backend_error);
    }

    #[test]
    fn top_level_error_is_terminal_even_with_text_and_blank_session() {
        let result = parse(&[text("partial"), json!({"type": "error", "sessionID": ""})]);
        assert!(!result.valid());
        assert!(result.backend_error);
        assert_eq!(result.answer, "partial");
    }

    #[test]
    fn empty_text_is_not_an_answer_and_bad_text_shape_is_rejected() {
        let empty = parse(&[text("")]);
        assert!(empty.answer.is_empty());
        let malformed = parse(&[json!({"type": "text", "part": {"text": 7}})]);
        assert!(malformed.errors.contains(&"invalid_text_part"));
        let wrong_type =
            parse(&[json!({"type": "text", "part": {"type": "reasoning", "text": "x"}})]);
        assert!(!wrong_type.valid());
    }

    #[test]
    fn malformed_duplicate_utf8_and_unterminated_records_are_rejected() {
        for bytes in [
            b"not json\n".as_slice(),
            b"{\"type\":\"text\",\"type\":\"error\"}\n".as_slice(),
            b"{\"type\":\"unknown\",\"x\":\"\xff\"}\n".as_slice(),
            b"{\"type\":\"step_finish\"}".as_slice(),
        ] {
            assert!(!parse_protocol(bytes).valid());
        }
    }

    #[test]
    fn session_conflicts_are_rejected_and_unknown_events_have_no_answer() {
        let mut other = text("suffix");
        other["sessionID"] = json!("session-two");
        let result = parse(&[text("prefix"), other]);
        assert!(result.errors.contains(&"conflicting_session_id"));
        assert_eq!(result.session_id.as_deref(), Some("session-one"));
        let unknown = parse(&[json!({"type": "future_event", "extra": true})]);
        assert_eq!(unknown.unknown_events, 1);
        assert!(unknown.answer.is_empty());
    }

    #[test]
    fn line_answer_and_depth_limits_are_enforced() {
        let mut huge = vec![b' '; LINE_LIMIT + 1];
        huge.push(b'\n');
        assert!(parse_protocol(&huge).errors.contains(&"line_limit"));
        let chunk = text(&"a".repeat(128 * 1024));
        let events = vec![chunk; 9];
        let result = parse(&events);
        assert_eq!(result.answer.len(), ANSWER_LIMIT);
        assert!(result.answer_truncated);
        assert!(result.errors.contains(&"answer_limit"));
        let mut nested = json!(null);
        for _ in 0..17 {
            nested = json!([nested]);
        }
        assert!(!parse(&[json!({"type": "future", "nested": nested})]).valid());
    }

    fn djinn_metadata(session: &Path) -> Value {
        json!({
            "status": "completed", "session_id": "opaque-session-id", "model": "native-model",
            "session_dir": session, "summary_path": session.join("summary.md"),
            "request_path": session.join("request.md"), "turn_dir": null, "response_path": null
        })
    }

    #[test]
    fn djinn_whole_pretty_json_accepts_trailing_whitespace_not_ndjson() {
        let session = Path::new("/workspace/.coven/jobs/job-test/session");
        let mut bytes = serde_json::to_vec_pretty(&djinn_metadata(session)).unwrap();
        bytes.extend_from_slice(b"\n \t\r\n");
        let result = decode_djinn(&bytes, session).unwrap();
        assert_eq!(result.session_id, "opaque-session-id");
        assert_eq!(result.model, "native-model");
        bytes.extend_from_slice(b"{}\n");
        assert!(decode_djinn(&bytes, session).is_err());
    }

    #[test]
    fn djinn_rejects_mixed_logs_duplicates_depth_utf8_and_json_limit() {
        let session = Path::new("/workspace/session");
        let valid = serde_json::to_vec(&djinn_metadata(session)).unwrap();
        let mut mixed = b"starting native agent\n".to_vec();
        mixed.extend_from_slice(&valid);
        assert!(decode_djinn(&mixed, session).is_err());
        assert!(
            decode_djinn(b"{\"status\":\"completed\",\"status\":\"failed\"}", session).is_err()
        );
        assert!(decode_djinn(b"{\"status\":\"\xff\"}", session).is_err());
        let mut nested = json!(null);
        for _ in 0..17 {
            nested = json!([nested]);
        }
        let mut deep = djinn_metadata(session);
        deep["unknown"] = nested;
        assert!(decode_djinn(&serde_json::to_vec(&deep).unwrap(), session).is_err());
        assert!(decode_djinn(&vec![b' '; DJINN_JSON_LIMIT + 1], session).is_err());
    }

    #[test]
    fn djinn_requires_exact_locally_constructed_paths() {
        let session = Path::new("/workspace/session");
        for key in ["session_dir", "summary_path", "request_path"] {
            let mut value = djinn_metadata(session);
            value[key] = json!("/elsewhere/secret");
            assert!(decode_djinn(&serde_json::to_vec(&value).unwrap(), session).is_err());
            value.as_object_mut().unwrap().remove(key);
            assert!(decode_djinn(&serde_json::to_vec(&value).unwrap(), session).is_err());
        }
        let mut value = djinn_metadata(session);
        value["summary_path"] = json!("/workspace/session/../session/summary.md");
        assert!(decode_djinn(&serde_json::to_vec(&value).unwrap(), session).is_err());
    }

    #[test]
    fn djinn_requires_completed_bounded_strings_and_explicit_null_turn_fields() {
        let session = Path::new("/workspace/session");
        for key in ["status", "session_id", "model", "turn_dir", "response_path"] {
            let mut value = djinn_metadata(session);
            value.as_object_mut().unwrap().remove(key);
            assert!(decode_djinn(&serde_json::to_vec(&value).unwrap(), session).is_err());
        }
        for (key, invalid) in [
            ("status", json!("failed")),
            ("status", json!(true)),
            ("session_id", json!("  ")),
            ("session_id", json!("s".repeat(1025))),
            ("model", json!(17)),
            ("model", json!("m".repeat(1025))),
            ("turn_dir", json!("/workspace/session/turns/1")),
            ("response_path", json!("/workspace/session/response.md")),
        ] {
            let mut value = djinn_metadata(session);
            value[key] = invalid;
            assert!(decode_djinn(&serde_json::to_vec(&value).unwrap(), session).is_err());
        }
    }

    #[test]
    fn path_candidates_preserve_order_and_never_switch_agents() {
        let path = std::env::join_paths(["/first", "/second", "/third"]).unwrap();
        let mut visited = Vec::new();
        let chosen = path_candidate(Some(&path), Agent::Djinn, |candidate| {
            visited.push(candidate.to_path_buf());
            (candidate == Path::new("/second/djinn")).then(|| PathBuf::from("/canonical/djinn"))
        });
        assert_eq!(chosen, Some(PathBuf::from("/canonical/djinn")));
        assert_eq!(
            visited,
            vec![
                PathBuf::from("/first/djinn"),
                PathBuf::from("/second/djinn")
            ]
        );
        assert!(
            path_candidate(Some(&path), Agent::Djinn, |candidate| {
                (candidate.file_name() == Some(OsStr::new("opencode")))
                    .then(|| candidate.to_path_buf())
            })
            .is_none()
        );
        assert!(
            path_candidate(None, Agent::Djinn, |_| panic!(
                "unset PATH has no candidates"
            ))
            .is_none()
        );
    }
}
