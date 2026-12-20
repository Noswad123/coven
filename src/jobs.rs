//! Opt-in foreground jobs. Process completion is not task verification.
use crate::error::{Error, Result};
use serde_json::{Value, json};
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::time::Duration;

mod presentation;
pub use presentation::{StderrProgress, render_human};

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

pub struct RunOptions {
    pub workspace: PathBuf,
    pub prompt_file: PathBuf,
    pub agent: Agent,
    /// Explicit library/test override; normal CLI calls resolve the agent on PATH.
    pub executable: Option<PathBuf>,
    pub execute: bool,
    pub timeout_seconds: u64,
    pub max_output_bytes: usize,
}

pub struct RunReport {
    pub cli_exit_code: u8,
    pub summary: Value,
    /// Presentation-only content, never injected into the persisted JSON summary.
    pub answer: Option<String>,
}

pub enum Progress {
    Prepared {
        agent: Agent,
        job_directory: PathBuf,
    },
    Started,
    Elapsed(Duration),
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

/// Read product data only; never resume a process or contact a provider.
pub fn show(job_directory: &Path) -> Result<Value> {
    #[cfg(target_os = "linux")]
    {
        linux::show(job_directory)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = job_directory;
        Err(Error("jobs_require_linux"))
    }
}

/// Read the record and its locally constructed answer path, without resuming.
/// Missing or unsafe answer data does not invalidate an otherwise readable record.
pub fn show_with_answer(job_directory: &Path) -> Result<RunReport> {
    #[cfg(target_os = "linux")]
    {
        linux::show_with_answer(job_directory)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = job_directory;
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

    fn now() -> u64 {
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

    fn write_new(path: &Path, bytes: &[u8]) -> Result<()> {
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

    fn sync_dir(path: &Path) -> Result<()> {
        File::open(path)?.sync_all()?;
        Ok(())
    }

    fn managed_directory(path: &Path, private: bool) -> Result<()> {
        match DirBuilder::new().mode(0o700).create(path) {
            Ok(()) => {
                fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
                sync_dir(path.parent().ok_or(Error("job_storage_parent"))?)?;
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(_) => return Err(Error("job_storage_unavailable")),
        }
        let metadata = fs::symlink_metadata(path)?;
        if !metadata.is_dir() || metadata.file_type().is_symlink() {
            return Err(Error("job_storage_symlink_or_type"));
        }
        if private && (metadata.mode() & 0o077 != 0 || metadata.uid() != unsafe { libc::geteuid() })
        {
            return Err(Error("job_storage_not_private"));
        }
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

    pub(super) fn run(
        options: &RunOptions,
        observer: Option<&mut dyn FnMut(Progress)>,
    ) -> Result<RunReport> {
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
        let prompt = read_prompt(&options.prompt_file)?;
        let text = std::str::from_utf8(&prompt).map_err(|_| Error("job_prompt_not_utf8"))?;
        if text.trim().is_empty() {
            return Err(Error("job_prompt_blank"));
        }
        let digest = format!("{:x}", Sha256::digest(&prompt));
        let preview_arguments = options.agent.arguments(Path::new("<new-job-session>"));
        let mut summary = json!({
            "schema_version": 1,
            "agent": options.agent,
            "status": "preflight",
            "execute": options.execute,
            "dry_run": !options.execute,
            "workspace": workspace,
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
        if !options.execute {
            return Ok(RunReport {
                cli_exit_code: 0,
                summary,
                answer: None,
            });
        }

        let coven = workspace.join(".coven");
        managed_directory(&coven, false)?;
        let jobs = coven.join("jobs");
        managed_directory(&jobs, true)?;
        let directory = tempfile::Builder::new()
            .prefix("job-")
            .tempdir_in(&jobs)?
            .keep();
        fs::set_permissions(&directory, fs::Permissions::from_mode(0o700))?;
        sync_dir(&jobs)?;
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
                if parent == workspace.as_path() {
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
        summary["status"] = json!("running");
        summary["started_at_unix_seconds"] = json!(now());
        summary["attempts"] = json!(1);
        let initial = serde_json::to_vec_pretty(&summary)?;
        write_new(&directory.join("running.json"), &initial)?;
        fs::hard_link(
            directory.join("running.json"),
            directory.join("result.json"),
        )?;
        sync_dir(&directory)?;

        // This is the only spawn boundary. No retries, fallback, or resume.
        let request = Request {
            executable,
            arguments,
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
                job_process::run_with_progress(&request, &mut |progress| {
                    observer(match progress {
                        TransportProgress::Started => Progress::Started,
                        TransportProgress::Elapsed(elapsed) => Progress::Elapsed(elapsed),
                    });
                })
            }
            None => job_process::run(&request),
        };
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
        write_new(&directory.join(options.agent.stdout_name()), stdout)?;
        write_new(&directory.join("stderr.log"), stderr)?;
        write_new(&directory.join("answer.txt"), protocol.answer.as_bytes())?;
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
        persist_final(&directory, &summary)?;
        Ok(RunReport {
            cli_exit_code: if accepted { 0 } else { 1 },
            summary,
            answer: Some(protocol.answer),
        })
    }

    fn persist_final(directory: &Path, summary: &Value) -> Result<()> {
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

    pub(super) fn show(directory: &Path) -> Result<Value> {
        let metadata = fs::symlink_metadata(directory)?;
        if !metadata.is_dir() || metadata.file_type().is_symlink() {
            return Err(Error("job_directory_invalid"));
        }
        let bytes = read_regular(&directory.join("result.json"), 1024 * 1024)?;
        let value = crate::strict_json::decode(&bytes)?;
        if value.get("schema_version").and_then(Value::as_u64) != Some(1)
            || value.get("task_verification").and_then(Value::as_str) != Some("not_performed")
        {
            return Err(Error("job_record_invalid"));
        }
        Ok(value)
    }

    pub(super) fn show_with_answer(directory: &Path) -> Result<RunReport> {
        let summary = show(directory)?;
        let answer = read_regular(&directory.join("answer.txt"), ANSWER_LIMIT)
            .ok()
            .and_then(|bytes| String::from_utf8(bytes).ok());
        Ok(RunReport {
            cli_exit_code: 0,
            summary,
            answer,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
