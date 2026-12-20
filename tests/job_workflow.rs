//! Linux CLI acceptance against an inert, cooperating process only. No provider,
//! network, credentials, or escaped standalone-server cleanup is exercised.
#![cfg(target_os = "linux")]

use serde_json::Value;
use std::{
    ffi::CString,
    fs::{self, File, OpenOptions},
    os::unix::{ffi::OsStrExt, fs::MetadataExt, process::CommandExt},
    path::{Path, PathBuf},
    process::{Child, Command, ExitStatus, Stdio},
    time::{Duration, Instant},
};
use tempfile::TempDir;

struct SuiteTempDir(Option<TempDir>);

impl SuiteTempDir {
    fn new() -> Self {
        let root = PathBuf::from(
            std::env::var_os("TMPDIR")
                .expect("QA must set TMPDIR to a verified disk-backed agent-test-runs directory"),
        )
        .canonicalize()
        .unwrap();
        assert!(!root.starts_with("/tmp") && !root.starts_with("/dev/shm"));
        let name = CString::new(root.as_os_str().as_bytes()).unwrap();
        let mut filesystem = std::mem::MaybeUninit::<libc::statfs>::uninit();
        assert_eq!(
            unsafe { libc::statfs(name.as_ptr(), filesystem.as_mut_ptr()) },
            0
        );
        let filesystem = unsafe { filesystem.assume_init() };
        assert_ne!(filesystem.f_type, 0x0102_1994, "TMPDIR is tmpfs");
        assert_ne!(filesystem.f_type, 0x8584_58f6, "TMPDIR is ramfs");
        assert!(filesystem.f_bavail as u64 * filesystem.f_bsize as u64 > 64 * 1024 * 1024);
        Self(Some(
            tempfile::Builder::new()
                .prefix("coven-job-")
                .tempdir_in(root)
                .unwrap(),
        ))
    }

    fn path(&self) -> &Path {
        self.0.as_ref().unwrap().path()
    }
}

impl Drop for SuiteTempDir {
    fn drop(&mut self) {
        if let Err(error) = self.0.take().unwrap().close() {
            if std::thread::panicking() {
                eprintln!("job fixture cleanup failed: {error}");
            } else {
                panic!("job fixture cleanup failed: {error}");
            }
        }
    }
}

// Declared after its SuiteTempDir: children are stopped and reaped before data
// removal, including assertion failures. The backend has no children and watches
// `stop` as a second cleanup path; its own runtime is bounded as well.
struct OwnedChild {
    child: Child,
    root: PathBuf,
    status: Option<ExitStatus>,
}

impl OwnedChild {
    fn spawn(command: &mut Command, root: &Path) -> Self {
        let stderr = OpenOptions::new()
            .create(true)
            .append(true)
            .open(root.join("cli.stderr"))
            .unwrap();
        stderr.set_len(0).unwrap();
        command
            .env("TMPDIR", root)
            .stdin(Stdio::null())
            .stdout(File::create(root.join("cli.stdout")).unwrap())
            .stderr(stderr)
            .process_group(0);
        Self {
            child: command.spawn().unwrap(),
            root: root.to_owned(),
            status: None,
        }
    }

    fn finish(&mut self, seconds: u64) -> ExitStatus {
        let deadline = Instant::now() + Duration::from_secs(seconds);
        loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                self.status = Some(status);
                return status;
            }
            assert!(Instant::now() < deadline, "owned child exceeded {seconds}s");
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

impl Drop for OwnedChild {
    fn drop(&mut self) {
        let _ = fs::write(self.root.join("stop"), b"stop");
        if self.status.is_some() {
            return;
        }
        if matches!(self.child.try_wait(), Ok(Some(_))) {
            return;
        }
        unsafe {
            libc::kill(self.child.id() as i32, libc::SIGINT);
        }
        let deadline = Instant::now() + Duration::from_secs(6);
        loop {
            if matches!(self.child.try_wait(), Ok(Some(_))) {
                return;
            }
            if Instant::now() >= deadline {
                unsafe {
                    libc::kill(-(self.child.id() as i32), libc::SIGKILL);
                }
                let _ = self.child.wait();
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

fn installed_rustc(root: &Path) -> PathBuf {
    let selected = std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into());
    let selected = PathBuf::from(selected);
    let mut compiler = if selected.components().count() == 1 {
        std::env::split_paths(&std::env::var_os("PATH").unwrap())
            .map(|base| base.join(&selected))
            .find(|path| path.is_file())
            .expect("installed rustc required")
            .canonicalize()
            .unwrap()
    } else {
        selected.canonicalize().unwrap()
    };
    if compiler.file_name().unwrap() == "rustup" {
        let mut command = Command::new(&compiler);
        command
            .args(["which", "rustc"])
            .env("RUSTUP_AUTO_INSTALL", "0");
        let mut child = OwnedChild::spawn(&mut command, root);
        assert!(
            child.finish(10).success(),
            "select an installed compiler with RUSTC"
        );
        compiler = PathBuf::from(fs::read_to_string(root.join("cli.stdout")).unwrap().trim())
            .canonicalize()
            .unwrap();
        assert_ne!(compiler.file_name().unwrap(), "rustup");
    }
    compiler
}

struct Case {
    temporary: SuiteTempDir,
    executable: PathBuf,
}

impl Case {
    fn new(mode: &str) -> Self {
        let temporary = SuiteTempDir::new();
        let root = temporary.path();
        let workspace = root.join("workspace ; $literal \"quoted\" \\tab\t");
        fs::create_dir(&workspace).unwrap();
        fs::write(workspace.join("workspace-marker"), b"selected workspace").unwrap();
        let trimmed = PathBuf::from(workspace.to_str().unwrap().trim());
        fs::create_dir(&trimmed).unwrap();
        fs::write(
            trimmed.join("workspace-marker"),
            b"different trimmed sibling",
        )
        .unwrap();
        fs::write(
            root.join("prompt -- literal.txt"),
            b"--model not-a-flag\n$(touch INJECTED); literal\n",
        )
        .unwrap();
        fs::write(root.join("mode"), mode).unwrap();
        let compiler = installed_rustc(root);
        let bin = root.join("agent bin ; $literal");
        fs::create_dir(&bin).unwrap();
        let executable = bin.join("opencode");
        let mut command = Command::new(compiler);
        command
            .arg("--edition=2021")
            .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/support/job_backend_fixture.rs"))
            .arg("-o")
            .arg(&executable)
            .env("RUSTUP_AUTO_INSTALL", "0");
        let mut child = OwnedChild::spawn(&mut command, root);
        assert!(
            child.finish(30).success(),
            "fixture rustc failed: {}",
            fs::read_to_string(root.join("cli.stderr")).unwrap()
        );
        drop(child);
        fs::remove_file(root.join("stop")).unwrap();
        fs::copy(&executable, bin.join("djinn")).unwrap();
        Self {
            temporary,
            executable,
        }
    }

    fn root(&self) -> &Path {
        self.temporary.path()
    }
    fn workspace(&self) -> PathBuf {
        self.root().join("workspace ; $literal \"quoted\" \\tab\t")
    }
    fn command(&self, execute: bool) -> Command {
        let mut command = self.default_command(execute);
        command.args(["--agent", "opencode"]);
        command
    }
    fn default_command(&self, execute: bool) -> Command {
        self.prompt_command(&self.root().join("prompt -- literal.txt"), execute)
    }
    fn prompt_command(&self, prompt: &Path, execute: bool) -> Command {
        let mut command = self.human_prompt_command(prompt, execute);
        command.arg("--json");
        command
    }
    fn human_command(&self, agent: Option<&str>, execute: bool) -> Command {
        let mut command =
            self.human_prompt_command(&self.root().join("prompt -- literal.txt"), execute);
        if let Some(agent) = agent {
            command.args(["--agent", agent]);
        }
        command
    }
    fn human_prompt_command(&self, prompt: &Path, execute: bool) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_coven"));
        command
            .args(["job", "run"])
            .arg(self.workspace())
            .arg("--prompt-file")
            .arg(prompt)
            .current_dir(self.root())
            .env("PATH", self.executable.parent().unwrap())
            .env("COVEN_JOB_FIXTURE", self.root());
        if !execute {
            command.arg("--dry-run");
        }
        command
    }
    fn run(&self, command: &mut Command) -> (ExitStatus, Vec<u8>, Vec<u8>) {
        let mut child = OwnedChild::spawn(command, self.root());
        let status = child.finish(12);
        (
            status,
            fs::read(self.root().join("cli.stdout")).unwrap(),
            fs::read(self.root().join("cli.stderr")).unwrap(),
        )
    }
    fn execute(&self) -> (ExitStatus, Value) {
        let (status, stdout, stderr) = self.run(&mut self.command(true));
        if status.success() {
            assert!(stderr.is_empty(), "JSON runs must suppress progress");
        }
        let record: Value = serde_json::from_slice(&stdout).unwrap_or_else(|error| {
            panic!(
                "{error}: stdout={} stderr={}",
                String::from_utf8_lossy(&stdout),
                String::from_utf8_lossy(&stderr)
            )
        });
        assert!(record["answer"].is_object());
        assert_eq!(
            record,
            serde_json::from_slice::<Value>(&fs::read(self.job().join("result.json")).unwrap())
                .unwrap()
        );
        (status, record)
    }
    fn job(&self) -> PathBuf {
        let jobs = fs::read_dir(self.workspace().join(".coven/jobs"))
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect::<Vec<_>>();
        assert_eq!(jobs.len(), 1);
        jobs[0].clone()
    }
    fn once(&self) {
        assert_eq!(
            fs::read(self.root().join("attempts")).unwrap(),
            b"attempt\n"
        );
        let pid: u32 = fs::read_to_string(self.root().join("started"))
            .unwrap()
            .parse()
            .unwrap();
        assert!(
            !Path::new("/proc").join(pid.to_string()).exists(),
            "fixture direct child was not reaped"
        );
    }
}

fn honest(record: &Value) {
    assert_eq!(record["schema_version"], 1);
    assert_eq!(record["attempts"], 1);
    assert_eq!(record["task_verification"], "not_performed");
    assert_eq!(record["process"]["child_reaped"], true);
    assert!(record["process"]["local_group_absent"].is_boolean());
    for key in ["server_cleanup_confirmed", "remote_cancellation_confirmed"] {
        assert_eq!(record[key], false);
        assert_eq!(record["process"][key], false);
    }
}

#[test]
fn preflight_is_json_without_storage_or_process() {
    let case = Case::new("happy");
    let (status, stdout, stderr) = case.run(&mut case.command(false));
    assert!(status.success());
    assert!(stderr.is_empty());
    let record: Value = serde_json::from_slice(&stdout).unwrap();
    assert_eq!(record["agent"], "opencode");
    assert_eq!(record["executable_resolution"], "PATH");
    assert_eq!(record["executable"], case.executable.to_str().unwrap());
    assert_eq!(record["status"], "preflight");
    assert_eq!(record["execute"], false);
    assert_eq!(record["dry_run"], true);
    assert_eq!(
        record["args"],
        serde_json::json!(["run", "--standalone", "--format", "json"])
    );
    assert_eq!(record["stdin"], "prompt_bytes_then_eof");
    assert_eq!(record["limits"]["timeout_seconds"], 600);
    assert_eq!(record["limits"]["max_output_bytes"], 4 * 1024 * 1024);
    assert!(record.get("job_directory").is_none());
    assert!(!case.workspace().join(".coven").exists());
    assert!(!case.root().join("attempts").exists());
}

#[test]
fn missing_prompt_is_actionable_and_paths_are_json_escaped_before_any_effects() {
    let case = Case::new("djinn-happy");
    let prompt = Path::new("missing\n\u{1b}[31m\"task.txt");
    let (status, stdout, stderr) = case.run(&mut case.prompt_command(prompt, true));
    assert_eq!(status.code(), Some(1));
    assert!(stdout.is_empty());
    let stderr = String::from_utf8(stderr).unwrap();
    assert!(stderr.contains("[ERROR] job_prompt_file_not_found"));
    assert!(stderr.contains("Prompt files must exist"));
    assert!(stderr.contains("current working directory, not the selected workspace"));
    assert!(stderr.contains(&serde_json::to_string(&prompt.to_string_lossy()).unwrap()));
    assert!(
        stderr
            .contains(&serde_json::to_string(&case.root().join(prompt).to_string_lossy()).unwrap())
    );
    assert!(!stderr.contains('\u{1b}'));
    assert_eq!(stderr.lines().count(), 1);
    assert!(!case.workspace().join(".coven").exists());
    assert!(!case.root().join("attempts").exists());
    assert!(!case.root().join("started").exists());
}

#[test]
fn workspace_only_prompt_requires_an_explicit_workspace_path() {
    let case = Case::new("djinn-happy");
    let prompt = case.workspace().join("task.txt");
    fs::write(&prompt, b"workspace prompt\n").unwrap();
    let (status, stdout, stderr) = case.run(&mut case.prompt_command(Path::new("task.txt"), true));
    assert_eq!(status.code(), Some(1));
    assert!(stdout.is_empty());
    let stderr = String::from_utf8(stderr).unwrap();
    assert!(stderr.contains("job_prompt_file_not_found"));
    assert!(stderr.contains("current working directory, not the selected workspace"));
    let relative = prompt.strip_prefix(case.root()).unwrap();
    let (status, stdout, stderr) = case.run(&mut case.prompt_command(relative, false));
    assert!(status.success(), "{}", String::from_utf8_lossy(&stderr));
    let record: Value = serde_json::from_slice(&stdout).unwrap();
    assert_eq!(record["status"], "preflight");
    assert_eq!(record["prompt"]["bytes"], b"workspace prompt\n".len());
    assert!(!case.workspace().join(".coven").exists());
    assert!(!case.root().join("attempts").exists());
}

#[test]
fn relative_prompt_selects_invocation_cwd_even_when_workspace_has_same_name() {
    use sha2::{Digest, Sha256};

    let case = Case::new("djinn-happy");
    let cwd_prompt = b"invocation cwd prompt\n";
    let workspace_prompt = b"different workspace prompt\n";
    fs::write(case.root().join("task.txt"), cwd_prompt).unwrap();
    fs::write(case.workspace().join("task.txt"), workspace_prompt).unwrap();
    let (status, stdout, stderr) = case.run(&mut case.prompt_command(Path::new("task.txt"), false));
    assert!(status.success(), "{}", String::from_utf8_lossy(&stderr));
    let record: Value = serde_json::from_slice(&stdout).unwrap();
    assert_eq!(
        record["prompt"]["sha256"],
        format!("{:x}", Sha256::digest(cwd_prompt))
    );
    assert_ne!(
        record["prompt"]["sha256"],
        format!("{:x}", Sha256::digest(workspace_prompt))
    );
    assert!(!case.workspace().join(".coven").exists());
    assert!(!case.root().join("attempts").exists());
}

#[test]
fn unsafe_or_invalid_prompts_fail_before_storage_or_spawn() {
    let case = Case::new("djinn-happy");
    std::os::unix::fs::symlink("prompt -- literal.txt", case.root().join("link.txt")).unwrap();
    let fifo = CString::new(case.root().join("fifo.txt").as_os_str().as_bytes()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
    fs::write(case.root().join("large.txt"), vec![b'p'; 64 * 1024 + 1]).unwrap();
    fs::write(case.root().join("invalid.txt"), b"\xff").unwrap();
    fs::write(case.root().join("blank.txt"), b" \n\t").unwrap();
    for (prompt, code) in [
        ("link.txt", "job_prompt_file_symlink_not_allowed"),
        ("fifo.txt", "job_prompt_file_not_regular"),
        (".", "job_prompt_file_not_regular"),
        ("large.txt", "job_prompt_file_too_large"),
        ("invalid.txt", "job_prompt_not_utf8"),
        ("blank.txt", "job_prompt_blank"),
    ] {
        let (status, stdout, stderr) = case.run(&mut case.prompt_command(Path::new(prompt), true));
        assert_eq!(status.code(), Some(1), "{prompt}");
        assert!(stdout.is_empty(), "{prompt}");
        assert!(String::from_utf8_lossy(&stderr).contains(code), "{prompt}");
        assert!(!case.workspace().join(".coven").exists());
        assert!(!case.root().join("attempts").exists());
        assert!(!case.root().join("started").exists());
    }
}

#[test]
fn happy_suffixes_multisteps_private_artifacts_and_readonly_show() {
    let case = Case::new("happy");
    let (status, record) = case.execute();
    assert!(status.success());
    honest(&record);
    assert_eq!(record["execute"], true);
    assert_eq!(record["dry_run"], false);
    assert_eq!(record["status"], "process_succeeded");
    assert_eq!(record["protocol"]["session_id"], "fixture-session");
    assert_eq!(record["protocol"]["final_event_required"], false);
    assert_eq!(record["answer"]["partial"], false);
    let job = case.job();
    for artifact in [
        "prompt.txt",
        "running.json",
        "result.json",
        "stdout.ndjson",
        "stderr.log",
        "answer.txt",
    ] {
        assert!(job.join(artifact).is_file(), "missing {artifact}");
    }
    assert_eq!(
        fs::read(job.join("answer.txt")).unwrap(),
        b"hello world again"
    );
    assert_eq!(fs::metadata(&job).unwrap().mode() & 0o777, 0o700);
    assert_eq!(
        fs::metadata(job.parent().unwrap()).unwrap().mode() & 0o777,
        0o700
    );
    let snapshot = || {
        let mut entries = fs::read_dir(&job)
            .unwrap()
            .map(|entry| {
                let path = entry.unwrap().path();
                let meta = fs::metadata(&path).unwrap();
                assert_eq!(meta.mode() & 0o777, 0o600);
                (
                    path.file_name().unwrap().to_owned(),
                    fs::read(&path).unwrap(),
                    meta.ino(),
                    meta.mtime(),
                    meta.mtime_nsec(),
                )
            })
            .collect::<Vec<_>>();
        entries.sort();
        entries
    };
    let before = snapshot();
    let initial: Value =
        serde_json::from_slice(&fs::read(job.join("running.json")).unwrap()).unwrap();
    assert_eq!(initial["status"], "running");
    assert_eq!(initial["attempts"], 1);
    // Remove the executable: show must only read retained data.
    fs::remove_file(&case.executable).unwrap();
    let mut show = Command::new(env!("CARGO_BIN_EXE_coven"));
    show.args(["job", "show"]).arg(&job).arg("--json");
    show.env("PATH", case.executable.parent().unwrap());
    let (status, stdout, stderr) = case.run(&mut show);
    assert!(status.success());
    assert!(stderr.is_empty());
    assert_eq!(serde_json::from_slice::<Value>(&stdout).unwrap(), record);
    assert_eq!(snapshot(), before);
    assert!(!case.workspace().join("INJECTED").exists());
    case.once();
}

#[test]
fn process_protocol_answer_and_backend_failures_remain_distinct() {
    for mode in ["nonzero", "malformed", "noanswer", "toperror"] {
        let case = Case::new(mode);
        let (status, record) = case.execute();
        assert_eq!(status.code(), Some(1), "{mode}: {record}");
        honest(&record);
        assert_eq!(record["status"], "not_completed");
        assert_eq!(record["process"]["outcome"], "exited");
        assert_eq!(
            record["process"]["exit_code"],
            if mode == "nonzero" { 7 } else { 0 }
        );
        assert_eq!(record["process"]["process_succeeded"], mode != "nonzero");
        assert_eq!(record["protocol"]["backend_error"], mode == "toperror");
        assert_eq!(
            record["protocol"]["valid"],
            !matches!(mode, "malformed" | "toperror")
        );
        assert_eq!(
            record["answer"]["available"],
            matches!(mode, "nonzero" | "toperror")
        );
        assert_eq!(record["answer"]["partial"], true);
        if mode == "malformed" {
            assert_eq!(
                record["protocol"]["errors"],
                serde_json::json!(["invalid_json"])
            );
        }
        case.once();
    }
}

#[test]
fn retry_error_fields_and_recoverable_tool_errors_do_not_retry_process() {
    let case = Case::new("recover");
    let (status, record) = case.execute();
    assert!(status.success());
    honest(&record);
    assert_eq!(record["protocol"]["valid"], true);
    assert_eq!(record["protocol"]["backend_error"], false);
    assert_eq!(
        fs::read(case.job().join("answer.txt")).unwrap(),
        b"recovered"
    );
    case.once();
}

#[test]
fn early_exit_zero_with_valid_answer_cannot_complete_an_incomplete_prompt() {
    let case = Case::new("no-input");
    const PROMPT_BYTES: usize = 64 * 1024;
    fs::write(
        case.root().join("prompt -- literal.txt"),
        vec![b'p'; PROMPT_BYTES],
    )
    .unwrap();
    let (status, record) = case.execute();
    honest(&record);
    case.once();
    assert_eq!(record["prompt"]["bytes"], PROMPT_BYTES);
    assert_eq!(record["process"]["exit_code"], 0);
    assert_eq!(record["protocol"]["valid"], true);
    assert_eq!(record["answer"]["available"], true);
    assert_eq!(
        fs::read(case.job().join("answer.txt")).unwrap(),
        b"recovered"
    );
    let capacity: usize = fs::read_to_string(case.root().join("stdin-capacity"))
        .unwrap()
        .parse()
        .unwrap();
    if capacity >= PROMPT_BYTES {
        // A nonreading child alone is not proof of partial pipe delivery. Linux
        // may accept all 64 KiB before the fixture runs and refuse every shrink.
        eprintln!(
            "COVERAGE UNAVAILABLE: early-exit incomplete-prompt assertion: stdin pipe \
             capacity {capacity} >= {PROMPT_BYTES}, and shrinking was unavailable; \
             no inference about unread versus undelivered bytes is made"
        );
        return;
    }
    assert_eq!(status.code(), Some(1), "{record}");
    assert_eq!(record["cli_exit_code"], 1);
    assert_eq!(record["status"], "not_completed");
    assert_eq!(record["process"]["outcome"], "capture_error");
    assert_eq!(record["process"]["process_succeeded"], false);
    assert_eq!(record["output"]["transport_complete"], false);
    assert_eq!(record["output"]["complete"], false);
    assert_eq!(record["answer"]["partial"], true);
    assert_eq!(
        serde_json::from_slice::<Value>(&fs::read(case.job().join("result.json")).unwrap())
            .unwrap(),
        record
    );
}

#[test]
fn output_overflow_is_bounded_and_direct_child_is_reaped() {
    let case = Case::new("overflow");
    let mut command = case.command(true);
    command.args(["--max-output-bytes", "1024"]);
    let (status, stdout, _) = case.run(&mut command);
    assert_eq!(status.code(), Some(1));
    let record: Value = serde_json::from_slice(&stdout).unwrap();
    honest(&record);
    assert_eq!(record["process"]["outcome"], "output_limit");
    assert_eq!(record["output"]["complete"], false);
    let job = case.job();
    let retained = fs::metadata(job.join("stdout.ndjson")).unwrap().len()
        + fs::metadata(job.join("stderr.log")).unwrap().len();
    assert_eq!(retained, 1024);
    assert_eq!(
        record["output"]["stdout_bytes"].as_u64().unwrap()
            + record["output"]["stderr_bytes"].as_u64().unwrap(),
        retained
    );
    case.once();
}

#[test]
fn deadline_is_bounded_and_direct_child_is_reaped() {
    let case = Case::new("hold");
    let mut command = case.command(true);
    command.args(["--timeout-seconds", "1"]);
    let started = Instant::now();
    let (status, stdout, _) = case.run(&mut command);
    assert_eq!(status.code(), Some(1));
    assert!(started.elapsed() < Duration::from_secs(8));
    let record: Value = serde_json::from_slice(&stdout).unwrap();
    honest(&record);
    assert_eq!(record["process"]["outcome"], "timeout");
    case.once();
}

#[test]
fn sigint_persists_cancellation_without_retry() {
    let case = Case::new("hold");
    let mut child = OwnedChild::spawn(&mut case.command(true), case.root());
    let deadline = Instant::now() + Duration::from_secs(8);
    while !case.root().join("started").exists() {
        assert!(
            Instant::now() < deadline,
            "fixture never reached ready state"
        );
        assert!(child.child.try_wait().unwrap().is_none());
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(
        unsafe { libc::kill(child.child.id() as i32, libc::SIGINT) },
        0
    );
    assert_eq!(child.finish(8).code(), Some(1));
    let record: Value =
        serde_json::from_slice(&fs::read(case.job().join("result.json")).unwrap()).unwrap();
    honest(&record);
    assert_eq!(record["process"]["outcome"], "cancelled");
    assert_eq!(record["status"], "not_completed");
    case.once();
}

#[test]
fn final_record_persistence_failure_cannot_report_cli_success() {
    let case = Case::new("persist");
    let (status, _, stderr) = case.run(&mut case.command(true));
    assert!(!status.success());
    assert!(String::from_utf8_lossy(&stderr).contains("job_final_persist_failed"));
    let job = case.job();
    assert!(job.join("result.pending").is_dir());
    assert_eq!(
        fs::read(job.join("result.json")).unwrap(),
        fs::read(job.join("running.json")).unwrap()
    );
    assert_eq!(fs::read(job.join("answer.txt")).unwrap(), b"recovered");
    case.once();
}

#[test]
fn default_djinn_preflight_resolves_only_private_path_without_effects() {
    let case = Case::new("djinn-happy");
    let (status, stdout, stderr) = case.run(&mut case.default_command(false));
    assert!(status.success(), "{}", String::from_utf8_lossy(&stderr));
    assert!(stderr.is_empty());
    let record: Value = serde_json::from_slice(&stdout).unwrap();
    assert_eq!(record["agent"], "djinn");
    assert_eq!(record["status"], "preflight");
    assert_eq!(record["execute"], false);
    assert_eq!(record["dry_run"], true);
    assert_eq!(
        record["executable"],
        case.executable.with_file_name("djinn").to_str().unwrap()
    );
    assert_eq!(record["stdin"], "closed");
    assert_eq!(record["executable_resolution"], "PATH");
    assert!(!case.workspace().join(".coven").exists());
    assert!(!case.root().join("attempts").exists());
}

#[test]
fn default_djinn_runs_native_session_and_collects_only_folder_summary() {
    let case = Case::new("djinn-happy");
    let (status, stdout, stderr) = case.run(&mut case.default_command(true));
    assert!(status.success(), "{}", String::from_utf8_lossy(&stderr));
    assert!(stderr.is_empty());
    let record: Value = serde_json::from_slice(&stdout).unwrap();
    honest(&record);
    assert_eq!(record["execute"], true);
    assert_eq!(record["dry_run"], false);
    assert_eq!(record["agent"], "djinn");
    assert_eq!(record["status"], "process_succeeded");
    assert_eq!(record["protocol"]["valid"], true);
    assert_eq!(record["protocol"]["session_id"], "fixture-native-session");
    assert_eq!(record["answer"]["partial"], false);
    let job = case.job();
    assert_eq!(
        serde_json::from_slice::<Value>(&fs::read(job.join("result.json")).unwrap()).unwrap(),
        record
    );
    assert!(record["answer"].is_object());
    assert!(!String::from_utf8_lossy(&stdout).contains("native folder answer"));
    let session = job.join("session");
    assert_eq!(
        record["args"],
        serde_json::json!(["session", "run", session, "--fg", "--json"])
    );
    let config: toml::Value = fs::read_to_string(session.join("djinn.toml"))
        .unwrap()
        .parse()
        .unwrap();
    let manifest_workspace = config["workspace"].as_str().unwrap();
    assert_eq!(
        manifest_workspace,
        format!("{}/.", case.workspace().display())
    );
    // Djinn trims the decoded string before canonicalizing it. Both candidate
    // directories exist, so omitting `/.` would select the wrong real workspace.
    let selected = fs::canonicalize(manifest_workspace.trim()).unwrap();
    let trimmed = PathBuf::from(case.workspace().to_str().unwrap().trim());
    assert_eq!(selected, fs::canonicalize(case.workspace()).unwrap());
    assert_ne!(selected, fs::canonicalize(&trimmed).unwrap());
    assert_eq!(
        fs::read(selected.join("workspace-marker")).unwrap(),
        b"selected workspace"
    );
    assert_eq!(
        fs::read(trimmed.join("workspace-marker")).unwrap(),
        b"different trimmed sibling"
    );
    assert_eq!(
        fs::read_dir(&trimmed).unwrap().count(),
        1,
        "trimmed sibling must remain untouched"
    );
    let prompt = fs::read(case.root().join("prompt -- literal.txt")).unwrap();
    assert_eq!(fs::read(job.join("prompt.txt")).unwrap(), prompt);
    assert_eq!(fs::read(session.join("request.md")).unwrap(), b"");
    assert_eq!(
        fs::read(job.join("answer.txt")).unwrap(),
        b"native folder answer\n"
    );
    let raw = fs::read(job.join("stdout.json")).unwrap();
    assert!(raw.starts_with(b"{\n"));
    let native: Value = serde_json::from_slice(&raw).unwrap();
    assert_eq!(native["status"], "completed");
    assert_eq!(
        native["summary_path"],
        session.join("summary.md").to_str().unwrap()
    );
    assert!(!job.join("stdout.ndjson").exists());
    for path in [
        job.join("prompt.txt"),
        job.join("running.json"),
        job.join("result.json"),
        job.join("stdout.json"),
        job.join("answer.txt"),
        session.join("djinn.toml"),
    ] {
        assert_eq!(fs::metadata(path).unwrap().mode() & 0o777, 0o600);
    }
    assert!(!case.workspace().join("INJECTED").exists());
    case.once();
}

#[test]
fn missing_default_djinn_does_not_fall_back_to_present_opencode() {
    let case = Case::new("happy");
    fs::remove_file(case.executable.with_file_name("djinn")).unwrap();
    assert!(case.executable.is_file());
    let (status, _, stderr) = case.run(&mut case.default_command(true));
    assert!(!status.success());
    assert!(
        String::from_utf8_lossy(&stderr).contains("job_agent_not_found_on_path"),
        "{}",
        String::from_utf8_lossy(&stderr)
    );
    assert!(!case.workspace().join(".coven").exists());
    assert!(!case.root().join("attempts").exists());
}

#[test]
fn dry_run_replaces_execute_flag_in_job_help_and_parser() {
    let case = Case::new("happy");
    let mut help = Command::new(env!("CARGO_BIN_EXE_coven"));
    help.args(["job", "run", "--help"])
        .env("PATH", case.executable.parent().unwrap());
    let (status, stdout, _) = case.run(&mut help);
    assert!(status.success());
    let help = String::from_utf8(stdout).unwrap();
    assert!(help.contains("--dry-run"));
    assert!(!help.contains("--execute"));

    let mut removed_flag = case.default_command(true);
    removed_flag.arg("--execute");
    let (status, _, stderr) = case.run(&mut removed_flag);
    assert_eq!(status.code(), Some(2));
    assert!(!case.workspace().join(".coven").exists());
    assert!(!case.root().join("attempts").exists());
    assert!(!stderr.is_empty());
}

#[test]
fn unknown_agent_is_refused_before_storage_or_spawn() {
    let case = Case::new("happy");
    let mut command = case.default_command(true);
    command.args(["--agent", "not-an-agent"]);
    let (status, _, stderr) = case.run(&mut command);
    assert_eq!(status.code(), Some(2));
    assert!(!case.workspace().join(".coven").exists());
    assert!(!case.root().join("attempts").exists());
    assert!(
        !stderr.is_empty(),
        "unknown agent must produce a diagnostic"
    );
}

#[test]
fn djinn_rejects_out_of_scope_summary_nonzero_and_malformed_result() {
    for mode in ["djinn-outside", "djinn-nonzero", "djinn-malformed"] {
        let case = Case::new(mode);
        fs::write(
            case.root().join("outside-summary.md"),
            b"DO NOT ACCEPT EXTERNAL ANSWER",
        )
        .unwrap();
        let (status, stdout, stderr) = case.run(&mut case.default_command(true));
        assert_eq!(
            status.code(),
            Some(1),
            "{mode}: {}",
            String::from_utf8_lossy(&stderr)
        );
        let record: Value = serde_json::from_slice(&stdout).unwrap();
        honest(&record);
        assert_eq!(record["agent"], "djinn");
        assert_eq!(record["status"], "not_completed");
        assert_eq!(record["answer"]["partial"], true);
        if mode == "djinn-nonzero" {
            assert_eq!(record["process"]["exit_code"], 7);
            assert_eq!(record["process"]["process_succeeded"], false);
        } else {
            assert_eq!(record["process"]["exit_code"], 0);
            assert_eq!(record["protocol"]["valid"], false);
            assert_eq!(record["answer"]["available"], false);
            assert!(fs::read(case.job().join("answer.txt")).unwrap().is_empty());
        }
        assert_ne!(
            fs::read(case.job().join("answer.txt")).unwrap(),
            b"DO NOT ACCEPT EXTERNAL ANSWER"
        );
        assert_eq!(
            serde_json::from_slice::<Value>(&fs::read(case.job().join("result.json")).unwrap())
                .unwrap(),
            record
        );
        case.once();
    }
}

fn terminal_safe(text: &str) {
    for control in [
        '\x1b', '\r', '\x07', '\x08', '\0', '\u{85}', '\u{202e}', '\u{2028}', '\u{2029}',
    ] {
        assert!(!text.contains(control), "raw terminal control {control:?}");
    }
}

#[test]
fn human_default_runs_show_multiline_answers_and_summary_for_both_agents() {
    for agent in [None, Some("opencode")] {
        let case = Case::new("human");
        let name = agent.unwrap_or("djinn");
        let (status, stdout, stderr) = case.run(&mut case.human_command(agent, true));
        assert!(status.success(), "{}", String::from_utf8_lossy(&stderr));
        let stdout = String::from_utf8(stdout).unwrap();
        let stderr = String::from_utf8(stderr).unwrap();
        assert!(stdout.starts_with(&format!("Agent: {name}\nModel: ")));
        assert!(stdout.contains(if agent.is_none() {
            "Model: fixture-model\n"
        } else {
            "Model: not recorded\n"
        }));
        for label in [
            "Workspace: ",
            "Duration: ",
            "Status: process succeeded",
            "Retained answer: ",
            "Job directory: ",
            "Task verification: not performed.",
        ] {
            assert!(stdout.contains(label), "missing {label}: {stdout}");
        }
        assert!(stdout.contains("Answer:\nfirst line\n\tsecond line\n"));
        assert!(
            !stdout.contains("\"schema_version\"")
                && serde_json::from_str::<Value>(&stdout).is_err()
        );
        assert!(stderr.starts_with(&format!("Prepared {name} job: ")));
        assert!(stderr.contains("\nAgent process started.\n"));
        assert!(!stderr.contains("first line"));
        terminal_safe(&stdout);
        terminal_safe(&stderr);
        let job = case.job();
        assert_eq!(
            fs::read(job.join("answer.txt")).unwrap(),
            b"first line\n\tsecond line\n"
        );
        let record: Value =
            serde_json::from_slice(&fs::read(job.join("result.json")).unwrap()).unwrap();
        honest(&record);
        assert_eq!(record["status"], "process_succeeded");
        assert!(record["answer"].is_object());
        assert!(
            !serde_json::to_string(&record)
                .unwrap()
                .contains("first line")
        );
        let seconds = record["finished_at_unix_seconds"].as_u64().unwrap()
            - record["started_at_unix_seconds"].as_u64().unwrap();
        assert!(stdout.contains(&format!("Duration: {seconds}s\n")));
        for (label, path) in [
            ("Workspace", case.workspace()),
            ("Retained answer", job.join("answer.txt")),
            ("Job directory", job.clone()),
        ] {
            let displayed: String = path
                .to_string_lossy()
                .chars()
                .map(|character| {
                    if character.is_control() {
                        character.escape_default().to_string()
                    } else {
                        character.to_string()
                    }
                })
                .collect();
            assert!(stdout.contains(&format!("{label}: {displayed}\n")));
        }
        case.once();
    }
}

#[test]
fn human_dry_run_is_concise_and_silent_without_effects_for_both_agents() {
    for agent in [None, Some("opencode")] {
        let case = Case::new("human");
        let mut command = case.human_command(agent, false);
        command.args(["--timeout-seconds", "7", "--max-output-bytes", "2048"]);
        let (status, stdout, stderr) = case.run(&mut command);
        assert!(status.success());
        assert!(stderr.is_empty());
        let stdout = String::from_utf8(stdout).unwrap();
        assert!(stdout.starts_with(&format!("Dry run: {}\n", agent.unwrap_or("djinn"))));
        assert!(stdout.contains("Limits: 7s timeout; 2048 bytes captured output"));
        assert!(stdout.contains("No agent started; no job data created."));
        assert!(!stdout.contains("\"schema_version\"") && !stdout.contains("Retained answer:"));
        terminal_safe(&stdout);
        command.arg("--json");
        let (status, stdout, stderr) = case.run(&mut command);
        assert!(status.success() && stderr.is_empty());
        let record: Value = serde_json::from_slice(&stdout).unwrap();
        assert_eq!(record["status"], "preflight");
        assert_eq!(record["limits"]["timeout_seconds"], 7);
        assert_eq!(record["limits"]["max_output_bytes"], 2048);
        assert!(!case.workspace().join(".coven").exists());
        assert!(!case.root().join("attempts").exists());
    }
}

#[test]
fn human_elapsed_progress_is_live_before_answer_and_stops_with_process() {
    let case = Case::new("progress");
    let mut child = OwnedChild::spawn(&mut case.human_command(None, true), case.root());
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let stderr = fs::read_to_string(case.root().join("cli.stderr")).unwrap();
        let elapsed = stderr.lines().any(|line| {
            line.strip_prefix("Elapsed: ")
                .and_then(|line| line.strip_suffix("s."))
                .and_then(|seconds| seconds.parse::<u64>().ok())
                .is_some_and(|seconds| seconds >= 5)
        });
        assert!(
            child.child.try_wait().unwrap().is_none(),
            "fixture must remain running until released"
        );
        assert!(fs::read(case.root().join("cli.stdout")).unwrap().is_empty());
        if elapsed {
            assert!(case.root().join("started").is_file());
            assert!(
                stderr.contains("Prepared djinn job:") && stderr.contains("Agent process started.")
            );
            terminal_safe(&stderr);
            break;
        }
        assert!(
            Instant::now() < deadline,
            "no live five-second progress tick: {stderr}"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    fs::write(case.root().join("release"), b"release").unwrap();
    assert!(child.finish(12).success());
    let stderr = fs::read(case.root().join("cli.stderr")).unwrap();
    let stdout = fs::read_to_string(case.root().join("cli.stdout")).unwrap();
    assert!(stdout.contains("Answer:\nfirst line\n\tsecond line"));
    assert!(!stdout.contains("Elapsed:"));
    terminal_safe(std::str::from_utf8(&stderr).unwrap());
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(fs::read(case.root().join("cli.stderr")).unwrap(), stderr);
    case.once();
}

#[test]
fn human_show_is_readonly_bounded_and_ignores_artifact_path_authority() {
    let case = Case::new("happy");
    assert!(case.execute().0.success());
    let job = case.job();
    fs::remove_file(&case.executable).unwrap();
    fs::remove_file(case.executable.with_file_name("djinn")).unwrap();
    let outside = case.root().join("outside-answer.txt");
    fs::write(&outside, b"EXTERNAL ANSWER MUST NOT BE READ").unwrap();
    let result = job.join("result.json");
    let mut record: Value = serde_json::from_slice(&fs::read(&result).unwrap()).unwrap();
    record["artifacts"]["answer"] = serde_json::json!(outside);
    fs::write(&result, serde_json::to_vec_pretty(&record).unwrap()).unwrap();
    let answer = job.join("answer.txt");
    for variant in [
        "valid",
        "bounded",
        "missing",
        "invalid",
        "oversized",
        "symlink",
        "fifo",
    ] {
        if variant != "valid" {
            fs::remove_file(&answer).unwrap();
            match variant {
                "bounded" => fs::write(&answer, vec![b'\x1b'; 1024 * 1024]).unwrap(),
                "missing" => {}
                "invalid" => fs::write(&answer, b"\xff").unwrap(),
                "oversized" => fs::write(&answer, vec![b'x'; 1024 * 1024 + 1]).unwrap(),
                "symlink" => std::os::unix::fs::symlink(&outside, &answer).unwrap(),
                "fifo" => {
                    let path = CString::new(answer.as_os_str().as_bytes()).unwrap();
                    assert_eq!(unsafe { libc::mkfifo(path.as_ptr(), 0o600) }, 0);
                }
                _ => unreachable!(),
            }
        }
        let snapshot = || {
            let mut entries = fs::read_dir(&job)
                .unwrap()
                .map(|entry| {
                    let path = entry.unwrap().path();
                    let meta = fs::symlink_metadata(&path).unwrap();
                    (
                        path.file_name().unwrap().to_owned(),
                        meta.mode(),
                        meta.ino(),
                        meta.len(),
                        meta.mtime(),
                        meta.mtime_nsec(),
                    )
                })
                .collect::<Vec<_>>();
            entries.sort();
            (fs::read(&result).unwrap(), entries)
        };
        let before = snapshot();
        for json in [false, true] {
            let mut command = Command::new(env!("CARGO_BIN_EXE_coven"));
            command
                .args(["job", "show"])
                .arg(&job)
                .env("PATH", case.root().join("no-agents"));
            if json {
                command.arg("--json");
            }
            let (status, stdout, stderr) = case.run(&mut command);
            assert!(
                status.success() && stderr.is_empty(),
                "{variant}: {}",
                String::from_utf8_lossy(&stderr)
            );
            if json {
                assert_eq!(serde_json::from_slice::<Value>(&stdout).unwrap(), record);
            } else {
                let stdout = String::from_utf8(stdout).unwrap();
                assert!(stdout.contains("Status: process succeeded"));
                assert!(!stdout.contains("EXTERNAL ANSWER MUST NOT BE READ"));
                if variant == "valid" {
                    assert!(stdout.contains("Answer:\nhello world again"));
                } else if variant == "bounded" {
                    assert!(
                        stdout.contains(
                            "Display truncated; full retained answer is at the path below."
                        )
                    );
                    assert!(stdout.len() <= 2 * 1024 * 1024 + 1);
                    assert_eq!(fs::read(&answer).unwrap(), vec![b'\x1b'; 1024 * 1024]);
                } else {
                    assert!(
                        stdout
                            .contains("No assistant answer is available in the retained job data."),
                        "{variant}: {stdout}"
                    );
                }
                terminal_safe(&stdout);
            }
            assert_eq!(snapshot(), before, "show changed retained data: {variant}");
            case.once();
        }
        // Restore an ordinary file for the next owned mutation, without opening
        // a FIFO or following a symlink during fixture cleanup.
        if fs::symlink_metadata(&answer).is_ok() {
            fs::remove_file(&answer).unwrap();
        }
        fs::write(&answer, b"hello world again").unwrap();
    }
    assert_eq!(
        fs::read(&outside).unwrap(),
        b"EXTERNAL ANSWER MUST NOT BE READ"
    );
    assert_eq!(case.job(), job);
}

#[test]
fn human_output_escapes_controls_without_rewriting_answer_or_json_metadata() {
    let case = Case::new("controls");
    let (status, stdout, stderr) = case.run(&mut case.human_command(None, true));
    assert!(status.success());
    let stdout = String::from_utf8(stdout).unwrap();
    terminal_safe(&stdout);
    terminal_safe(std::str::from_utf8(&stderr).unwrap());
    let raw = "first line\n\tsecond line\r\x1b[2J\x1b]52;c;clipboard\x07\x08\0\u{85}\u{202e}\u{2028}\u{2029}";
    let job = case.job();
    assert_eq!(fs::read(job.join("answer.txt")).unwrap(), raw.as_bytes());
    assert!(stdout.contains("first line\n\tsecond line\\r\\u{1b}[2J"));
    assert!(
        stdout
            .contains("\\u{1b}]52;c;clipboard\\u{7}\\u{8}\\u{0}\\u{85}\\u{202e}\\u{2028}\\u{2029}")
    );
    let result = job.join("result.json");
    let mut record: Value = serde_json::from_slice(&fs::read(&result).unwrap()).unwrap();
    assert_eq!(
        record["protocol"]["model"],
        "fixture-model\r\x1b]0;title\x07\u{202e}\nmodel"
    );
    record["workspace"] = serde_json::json!("/owned\npath\r\x1b[2J\u{202e}");
    fs::write(&result, serde_json::to_vec_pretty(&record).unwrap()).unwrap();
    let retained = fs::read(&result).unwrap();
    for json in [false, true] {
        let mut show = Command::new(env!("CARGO_BIN_EXE_coven"));
        show.args(["job", "show"])
            .arg(&job)
            .env("PATH", case.root().join("no-agents"));
        if json {
            show.arg("--json");
        }
        let (status, stdout, stderr) = case.run(&mut show);
        assert!(status.success() && stderr.is_empty());
        if json {
            assert_eq!(serde_json::from_slice::<Value>(&stdout).unwrap(), record);
        } else {
            let text = String::from_utf8(stdout).unwrap();
            terminal_safe(&text);
            assert!(text.contains("Workspace: /owned\\npath\\r\\u{1b}[2J\\u{202e}\nDuration:"));
            assert!(text.contains(
                "Model: fixture-model\\r\\u{1b}]0;title\\u{7}\\u{202e}\\nmodel\nWorkspace:"
            ));
        }
        assert_eq!(fs::read(&result).unwrap(), retained);
        assert_eq!(fs::read(job.join("answer.txt")).unwrap(), raw.as_bytes());
    }
    case.once();
}

#[test]
fn human_failed_backend_labels_partial_answer_and_preserves_exit_and_record() {
    let case = Case::new("nonzero");
    let (status, stdout, stderr) = case.run(&mut case.human_command(Some("opencode"), true));
    assert_eq!(status.code(), Some(1));
    let stdout = String::from_utf8(stdout).unwrap();
    assert!(stdout.contains("Status: not completed"));
    assert!(stdout.contains("Process outcome: exited"));
    assert!(stdout.contains("Partial answer (job did not complete):\nrecovered"));
    assert!(stdout.contains("Task verification: not performed."));
    assert!(
        !stdout.contains("Status: process succeeded")
            && !stdout.contains("Task verification: verified")
    );
    terminal_safe(&stdout);
    terminal_safe(std::str::from_utf8(&stderr).unwrap());
    let job = case.job();
    let bytes = fs::read(job.join("result.json")).unwrap();
    let record: Value = serde_json::from_slice(&bytes).unwrap();
    honest(&record);
    assert_eq!(record["cli_exit_code"], 1);
    assert_eq!(record["process"]["exit_code"], 7);
    assert_eq!(record["answer"]["partial"], true);
    let mut show = Command::new(env!("CARGO_BIN_EXE_coven"));
    show.args(["job", "show"])
        .arg(&job)
        .arg("--json")
        .env("PATH", case.root().join("no-agents"));
    let (status, stdout, stderr) = case.run(&mut show);
    assert!(status.success() && stderr.is_empty());
    assert_eq!(serde_json::from_slice::<Value>(&stdout).unwrap(), record);
    assert_eq!(fs::read(job.join("result.json")).unwrap(), bytes);
    assert_eq!(fs::read(job.join("answer.txt")).unwrap(), b"recovered");
    case.once();
}
