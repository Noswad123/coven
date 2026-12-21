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
// removal, including assertion failures. Staged lineage backends guard their
// nested CLI handles; shared `stop` permits cooperative teardown before signals.
struct OwnedChild {
    child: Child,
    root: PathBuf,
    status: Option<ExitStatus>,
}

impl OwnedChild {
    fn spawn(command: &mut Command, root: &Path) -> Self {
        // Keep the installed compiler's HOME/cache, but never let a Coven
        // fallback or its inherited editor/backend environment use the real home.
        if command.get_program() == std::ffi::OsStr::new(env!("CARGO_BIN_EXE_coven")) {
            command.env("HOME", root.join("home"));
        }
        let selected = command
            .get_envs()
            .find(|(key, _)| *key == "XDG_DATA_HOME")
            .and_then(|(_, value)| value);
        if let Some(selected) = selected {
            let selected = Path::new(selected);
            assert!(
                selected.is_absolute() && selected.starts_with(root),
                "test XDG namespace must be case-owned"
            );
        } else {
            command.env("XDG_DATA_HOME", root.join("data-home"));
        }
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
        if self.root.join("lineage-guard").exists() {
            let deadline = Instant::now() + Duration::from_secs(6);
            while Instant::now() < deadline {
                if matches!(self.child.try_wait(), Ok(Some(_))) {
                    return;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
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
        if mode.starts_with("lineage-") {
            std::os::unix::fs::symlink(env!("CARGO_BIN_EXE_coven"), bin.join("coven")).unwrap();
            fs::write(root.join("lineage-guard"), b"cooperative nested cleanup").unwrap();
        }
        if mode.starts_with("managed-") {
            fs::write(root.join("lineage-guard"), b"cooperative managed cleanup").unwrap();
        }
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
    fn data_home(&self) -> PathBuf {
        self.root().join("data-home")
    }
    fn store(&self) -> PathBuf {
        self.data_home().join("coven/jobs")
    }
    fn no_job_data(&self) {
        assert!(!self.workspace().join(".coven").exists());
        assert!(!self.store().exists());
    }
    fn jobs(&self) -> Vec<PathBuf> {
        fs::read_dir(self.store())
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| {
                path.file_name()
                    .unwrap()
                    .to_str()
                    .is_some_and(|name| name.starts_with("job-"))
            })
            .collect()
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
            .env("XDG_DATA_HOME", self.data_home())
            .env_remove("COVEN_JOB_CONTEXT")
            .env_remove("COVEN_JOB_FIXTURE_STAGE")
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
        let jobs = self.jobs();
        assert_eq!(jobs.len(), 1);
        assert!(!self.workspace().join(".coven").exists());
        assert_eq!(jobs[0].parent().unwrap(), self.store());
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
    case.no_job_data();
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
    case.no_job_data();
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
    case.no_job_data();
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
    case.no_job_data();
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
        case.no_job_data();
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
    case.no_job_data();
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
    case.no_job_data();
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
    case.no_job_data();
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
    case.no_job_data();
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
        case.no_job_data();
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

fn run_lineage(case: &Case, command: &mut Command) -> (ExitStatus, Value) {
    let ambient_marker = std::env::var_os("COVEN_JOB_FIXTURE_UNRELATED");
    command.env("COVEN_JOB_FIXTURE_UNRELATED", "retained unrelated value");
    command.args(["--timeout-seconds", "25", "--max-output-bytes", "65536"]);
    let mut child = OwnedChild::spawn(command, case.root());
    let status = child.finish(40);
    assert_eq!(
        std::env::var_os("COVEN_JOB_FIXTURE_UNRELATED"),
        ambient_marker
    );
    let stdout = fs::read(case.root().join("cli.stdout")).unwrap();
    let stderr = fs::read(case.root().join("cli.stderr")).unwrap();
    assert!(
        stdout.len() <= 256 * 1024 && stderr.is_empty(),
        "{}",
        String::from_utf8_lossy(&stderr)
    );
    let record: Value = serde_json::from_slice(&stdout).unwrap();
    let job = Path::new(record["job_directory"].as_str().unwrap());
    assert_eq!(
        serde_json::from_slice::<Value>(&fs::read(job.join("result.json")).unwrap()).unwrap(),
        record
    );
    (status, record)
}

fn staged_job(case: &Case, stage: &str) -> PathBuf {
    PathBuf::from(fs::read_to_string(case.root().join(format!("stage-{stage}.job"))).unwrap())
}

fn record_at(job: &Path) -> Value {
    serde_json::from_slice(&fs::read(job.join("result.json")).unwrap()).unwrap()
}

fn check_association(
    case: &Case,
    job: &Path,
    association: &str,
    parent: Option<&Path>,
    root: &Path,
    depth: u64,
) {
    let final_record = record_at(job);
    honest(&final_record);
    let initial: Value =
        serde_json::from_slice(&fs::read(job.join("running.json")).unwrap()).unwrap();
    assert_eq!(initial["status"], "running");
    assert_eq!(initial["lineage"], final_record["lineage"]);
    let id = job.file_name().unwrap().to_str().unwrap();
    let root_id = root.file_name().unwrap().to_str().unwrap();
    let lineage = &final_record["lineage"];
    assert_eq!(lineage["version"], 1);
    assert_eq!(lineage["basis"], "unauthenticated");
    assert_eq!(lineage["association"], association);
    assert_eq!(lineage["job_id"], id);
    assert_eq!(
        lineage["parent_job_id"],
        parent
            .map(|path| serde_json::json!(path.file_name().unwrap().to_str().unwrap()))
            .unwrap_or(Value::Null)
    );
    assert_eq!(lineage["root_job_id"], root_id);
    assert_eq!(lineage["depth"], depth);
    assert_eq!(lineage["propagation"]["status"], "ready");
    assert_eq!(lineage["propagation"]["diagnostic"], Value::Null);
    if association != "detached" {
        assert_eq!(lineage["diagnostic"], Value::Null);
    }
    let context: Value =
        serde_json::from_slice(&fs::read(job.join("fixture-context.json")).unwrap()).unwrap();
    assert_eq!(
        context,
        serde_json::json!({"version":1,"workspace":case.workspace(),"job_id":id,"root_job_id":root_id,"depth":depth})
    );
    assert_eq!(
        fs::read(job.join("fixture-unrelated.txt")).unwrap(),
        b"retained unrelated value"
    );
}

fn check_lineage_processes(case: &Case, jobs: usize) {
    let entries = case.jobs();
    assert_eq!(entries.len(), jobs);
    assert_eq!(
        fs::read_to_string(case.root().join("attempts"))
            .unwrap()
            .lines()
            .count(),
        jobs
    );
    for directory in entries {
        for entry in fs::read_dir(directory).unwrap() {
            let path = entry.unwrap().path();
            if path.extension().is_some_and(|extension| extension == "pid") {
                let pid: u32 = fs::read_to_string(path).unwrap().parse().unwrap();
                assert!(
                    !Path::new("/proc").join(pid.to_string()).exists(),
                    "owned nested process {pid} was not reaped"
                );
            }
        }
    }
}

fn children_json(case: &Case, parent: &Path, code: i32, count: usize) -> Value {
    let mut command = Command::new(env!("CARGO_BIN_EXE_coven"));
    command
        .args(["job", "children"])
        .arg(parent)
        .arg("--json")
        .current_dir(case.workspace())
        .env("PATH", case.root().join("no-agents"))
        .env("COVEN_JOB_CONTEXT", "query must ignore ambient context");
    let (status, stdout, stderr) = case.run(&mut command);
    assert_eq!(status.code(), Some(code));
    assert!(stderr.is_empty());
    assert!(stdout.len() <= 512 * 1024);
    let report: Value = serde_json::from_slice(&stdout).unwrap();
    assert_eq!(report["contract"], "coven.job-children.v1");
    assert_eq!(report["schema_version"], 1);
    assert_eq!(
        report["parent_job_id"],
        parent.file_name().unwrap().to_str().unwrap()
    );
    assert_eq!(report["coverage"], "recorded_direct_children_only");
    assert_eq!(report["association_authenticated"], false);
    assert_eq!(report["liveness"], "not_checked");
    assert_eq!(report["counts"]["children"], count);
    assert_eq!(report["children"].as_array().unwrap().len(), count);
    assert_eq!(report["inspection"]["suggested_exit_code"], code);
    assert_eq!(report["inspection"]["complete"], code == 0);
    for row in report["children"].as_array().unwrap() {
        assert_eq!(row["liveness"], "not_checked");
        assert_eq!(row["task_verification"], "not_performed");
        assert!(row.get("model").is_none() && row.get("answer").is_none());
    }
    report
}

type DiskEntry = (PathBuf, u32, u64, i64, i64, u64, Option<Vec<u8>>);

// Callers supply a job/store/legacy suffix wholly inside their owned TempDir.
fn private_tree(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    fs::create_dir_all(path).unwrap();
    for directory in path.ancestors().take(3) {
        fs::set_permissions(directory, fs::Permissions::from_mode(0o700)).unwrap();
    }
}

fn owned_snapshot(root: &Path) -> Vec<DiskEntry> {
    let mut pending = vec![root.to_path_buf()];
    let mut snapshot = Vec::new();
    while let Some(path) = pending.pop() {
        let meta = fs::symlink_metadata(&path).unwrap();
        if meta.is_dir() {
            pending.extend(
                fs::read_dir(&path)
                    .unwrap()
                    .map(|entry| entry.unwrap().path()),
            );
        }
        let bytes = if meta.is_file() {
            Some(fs::read(&path).unwrap())
        } else {
            None
        };
        snapshot.push((
            path.strip_prefix(root).unwrap().to_path_buf(),
            meta.mode(),
            meta.ino(),
            meta.mtime(),
            meta.mtime_nsec(),
            meta.len(),
            bytes,
        ));
    }
    snapshot.sort();
    snapshot
}

#[test]
fn lineage_mixed_children_have_independent_outcomes_without_parent_index_writes() {
    let case = Case::new("lineage-mixed");
    let (status, parent) = run_lineage(&case, &mut case.default_command(true));
    assert!(status.success());
    let root = staged_job(&case, "root");
    let a = staged_job(&case, "a");
    let b = staged_job(&case, "b");
    check_association(&case, &root, "root", None, &root, 0);
    for child in [&a, &b] {
        check_association(&case, child, "inherited", Some(&root), &root, 1);
    }
    assert_ne!(a, b);
    let before = owned_snapshot(&case.store());
    let report = children_json(&case, &root, 0, 2);
    let legacy = case.workspace().join(".coven/jobs");
    private_tree(&legacy);
    std::os::unix::fs::symlink(&root, legacy.join(root.file_name().unwrap())).unwrap();
    let relative = Path::new(".coven/jobs").join(root.file_name().unwrap());
    let workspace_before = owned_snapshot(&case.workspace());
    for operand in [relative.clone(), Path::new(".").join(&relative)] {
        assert_eq!(children_json(&case, &operand, 0, 2), report);
        assert_eq!(owned_snapshot(&case.store()), before);
        assert_eq!(owned_snapshot(&case.workspace()), workspace_before);
    }
    assert_eq!(report["inspection"]["tracking_available"], true);
    assert_eq!(report["counts"]["unknown_child_results"], 0);
    for (job, status, exit) in [(&a, "process_succeeded", 0), (&b, "not_completed", 7)] {
        let row = report["children"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["job_id"] == job.file_name().unwrap().to_str().unwrap())
            .unwrap();
        assert_eq!(row["status"], status);
        assert_eq!(row["exit_code"], exit);
        assert_eq!(row["process_outcome"], "exited");
    }
    assert_eq!(owned_snapshot(&case.store()), before);
    assert_eq!(record_at(&root), parent);
    assert_eq!(parent["status"], "process_succeeded");
    assert_eq!(
        fs::read(root.join("answer.txt")).unwrap(),
        b"lineage answer root\n"
    );
    assert!(!root.join("children.json").exists());
    let mut show = Command::new(env!("CARGO_BIN_EXE_coven"));
    show.args(["job", "show"])
        .arg(&root)
        .arg("--json")
        .env("PATH", case.root().join("no-agents"));
    let (status, stdout, stderr) = case.run(&mut show);
    assert!(status.success() && stderr.is_empty());
    assert_eq!(serde_json::from_slice::<Value>(&stdout).unwrap(), parent);
    check_lineage_processes(&case, 3);
}

#[test]
fn lineage_chain_queries_only_direct_edges_and_replaces_context_each_generation() {
    let case = Case::new("lineage-chain");
    assert!(
        run_lineage(&case, &mut case.default_command(true))
            .0
            .success()
    );
    let root = staged_job(&case, "root");
    let child = staged_job(&case, "child");
    let grandchild = staged_job(&case, "grandchild");
    check_association(&case, &root, "root", None, &root, 0);
    check_association(&case, &child, "inherited", Some(&root), &root, 1);
    check_association(&case, &grandchild, "inherited", Some(&child), &root, 2);
    for (parent, direct) in [(&root, &child), (&child, &grandchild)] {
        let report = children_json(&case, parent, 0, 1);
        assert_eq!(
            report["children"][0]["job_id"],
            direct.file_name().unwrap().to_str().unwrap()
        );
    }
    children_json(&case, &grandchild, 0, 0);
    check_lineage_processes(&case, 3);
}

#[test]
fn lineage_failed_parent_keeps_successful_registered_child_visible() {
    let case = Case::new("lineage-parent-fail");
    let (status, parent) = run_lineage(&case, &mut case.default_command(true));
    assert_eq!(status.code(), Some(1));
    let root = staged_job(&case, "root");
    let child = staged_job(&case, "child");
    check_association(&case, &root, "root", None, &root, 0);
    check_association(&case, &child, "inherited", Some(&root), &root, 1);
    let before = fs::read(root.join("result.json")).unwrap();
    let report = children_json(&case, &root, 0, 1);
    assert_eq!(report["children"][0]["status"], "process_succeeded");
    assert_eq!(
        report["children"][0]["job_id"],
        child.file_name().unwrap().to_str().unwrap()
    );
    assert_eq!(parent["status"], "not_completed");
    assert_eq!(parent["process"]["exit_code"], 7);
    assert_eq!(fs::read(root.join("result.json")).unwrap(), before);
    check_lineage_processes(&case, 2);
}

#[test]
fn lineage_invalid_context_detaches_and_propagates_fresh_root_without_foreign_effects() {
    let ambient = std::env::var_os("COVEN_JOB_CONTEXT");
    for diagnostic in [
        "context_malformed",
        "stale_parent",
        "cross_workspace",
        "context_not_utf8",
        "depth_limit",
    ] {
        let case = Case::new("lineage-context");
        let foreign = case.root().join("foreign workspace");
        fs::create_dir(&foreign).unwrap();
        fs::write(foreign.join("sentinel"), b"foreign unchanged").unwrap();
        let foreign_before = owned_snapshot(&foreign);
        let workspace = if diagnostic == "cross_workspace" {
            foreign.clone()
        } else {
            case.workspace()
        };
        let mut context = serde_json::json!({"version":1,"workspace":workspace,"job_id":"job-absent","root_job_id":"job-absent","depth":0});
        if diagnostic == "stale_parent" {
            private_tree(&case.store());
        }
        if diagnostic == "depth_limit" {
            context["depth"] = serde_json::json!(4);
        }
        let raw = match diagnostic {
            "context_malformed" => std::ffi::OsString::from("{bad"),
            "context_not_utf8" => std::ffi::OsStr::from_bytes(b"\xff").to_owned(),
            _ => serde_json::to_string(&context).unwrap().into(),
        };
        let mut command = case.default_command(true);
        command.env("COVEN_JOB_CONTEXT", &raw);
        let (status, record) = run_lineage(&case, &mut command);
        assert!(status.success(), "{diagnostic}: {record}");
        let job = staged_job(&case, "root");
        check_association(&case, &job, "detached", None, &job, 0);
        assert_eq!(record["lineage"]["diagnostic"], diagnostic);
        assert_eq!(owned_snapshot(&foreign), foreign_before);
        assert_eq!(std::env::var_os("COVEN_JOB_CONTEXT"), ambient);
        check_lineage_processes(&case, 1);
    }
}

#[test]
fn lineage_invalid_context_dry_run_allocates_no_job_or_registration() {
    let case = Case::new("lineage-context");
    for raw in [
        "{bad",
        r#"{"version":1,"workspace":"/foreign-not-opened","job_id":"job-absent","root_job_id":"job-absent","depth":0}"#,
    ] {
        let mut command = case.default_command(false);
        command.env("COVEN_JOB_CONTEXT", raw);
        let (status, stdout, stderr) = case.run(&mut command);
        assert!(status.success() && stderr.is_empty());
        let record: Value = serde_json::from_slice(&stdout).unwrap();
        assert_eq!(record["lineage"]["association"], "detached");
        assert_eq!(record["lineage"]["job_id"], Value::Null);
        assert_eq!(record["lineage"]["root_job_id"], Value::Null);
        assert_eq!(record["lineage"]["propagation"]["status"], "not_finalized");
        case.no_job_data();
        assert!(!case.root().join("attempts").exists());
        assert!(!case.root().join("stage-root.job").exists());
    }
}

#[test]
fn lineage_queries_are_readonly_and_honest_about_unknown_running_and_legacy_data() {
    let case = Case::new("lineage-single");
    assert!(
        run_lineage(&case, &mut case.default_command(true))
            .0
            .success()
    );
    let root = staged_job(&case, "root");
    let child = staged_job(&case, "child");
    fs::remove_file(&case.executable).unwrap();
    fs::remove_file(case.executable.with_file_name("djinn")).unwrap();
    let result = child.join("result.json");
    let original = fs::read(&result).unwrap();
    let parent_original = fs::read(root.join("result.json")).unwrap();
    let sentinel = case.root().join("not-an-answer");
    fs::write(&sentinel, b"PRIVATE CONTENT MUST NOT BE PROJECTED").unwrap();
    for artifact in ["answer.txt", "prompt.txt"] {
        fs::remove_file(child.join(artifact)).unwrap();
        let path = CString::new(child.join(artifact).as_os_str().as_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(path.as_ptr(), 0o600) }, 0);
    }
    for (variant, code, status, diagnostic) in [
        ("poisoned", 0, "process_succeeded", None),
        (
            "running",
            0,
            "recorded_running",
            Some("stale_unknown_liveness"),
        ),
        ("missing", 1, "unknown", Some("missing_record")),
        ("malformed", 1, "unknown", Some("malformed_record")),
        ("conflicting", 1, "unknown", Some("conflicting_result")),
    ] {
        fs::write(&result, &original).unwrap();
        match variant {
            "poisoned" => {
                let mut value: Value = serde_json::from_slice(&original).unwrap();
                value["artifacts"]["answer"] = serde_json::json!(sentinel);
                value["protocol"]["errors"] =
                    serde_json::json!(["PRIVATE CONTENT MUST NOT BE PROJECTED"]);
                fs::write(&result, serde_json::to_vec(&value).unwrap()).unwrap();
            }
            "running" => fs::write(&result, fs::read(child.join("running.json")).unwrap()).unwrap(),
            "missing" => fs::remove_file(&result).unwrap(),
            "malformed" => fs::write(&result, b"{bad").unwrap(),
            "conflicting" => {
                let mut value: Value = serde_json::from_slice(&original).unwrap();
                value["lineage"]["job_id"] = serde_json::json!("job-other");
                fs::write(&result, serde_json::to_vec(&value).unwrap()).unwrap();
            }
            _ => unreachable!(),
        }
        let before = owned_snapshot(&case.store());
        let report = children_json(&case, &root, code, 1);
        assert_eq!(report["children"][0]["status"], status, "{variant}");
        assert_eq!(
            report["children"][0]["diagnostic"],
            diagnostic.map(Value::from).unwrap_or(Value::Null)
        );
        assert_eq!(
            report["counts"]["unknown_child_results"],
            usize::from(code == 1)
        );
        assert!(
            !serde_json::to_string(&report)
                .unwrap()
                .contains("PRIVATE CONTENT")
        );
        assert_eq!(owned_snapshot(&case.store()), before);
        assert_eq!(fs::read(root.join("result.json")).unwrap(), parent_original);
    }
    let mut legacy: Value = serde_json::from_slice(&parent_original).unwrap();
    legacy.as_object_mut().unwrap().remove("lineage");
    fs::write(
        root.join("running.json"),
        serde_json::to_vec(&legacy).unwrap(),
    )
    .unwrap();
    fs::write(
        root.join("result.json"),
        serde_json::to_vec(&legacy).unwrap(),
    )
    .unwrap();
    let before = owned_snapshot(&case.store());
    let report = children_json(&case, &root, 1, 0);
    assert_eq!(report["inspection"]["tracking_available"], false);
    assert!(
        report["inspection"]["reasons"]
            .as_array()
            .unwrap()
            .contains(&serde_json::json!("legacy_parent"))
    );
    let mut show = Command::new(env!("CARGO_BIN_EXE_coven"));
    show.args(["job", "show"])
        .arg(&root)
        .arg("--json")
        .env("PATH", case.root().join("no-agents"));
    let (status, stdout, stderr) = case.run(&mut show);
    assert!(status.success() && stderr.is_empty());
    assert_eq!(serde_json::from_slice::<Value>(&stdout).unwrap(), legacy);
    assert_eq!(owned_snapshot(&case.store()), before);
    check_lineage_processes(&case, 2);
}

#[test]
fn lineage_concurrent_real_child_clis_register_without_lost_updates() {
    let case = Case::new("lineage-concurrent");
    assert!(
        run_lineage(&case, &mut case.default_command(true))
            .0
            .success()
    );
    let root = staged_job(&case, "root");
    let a = staged_job(&case, "a");
    let b = staged_job(&case, "b");
    assert_ne!(a, b);
    check_association(&case, &root, "root", None, &root, 0);
    for job in [&a, &b] {
        check_association(&case, job, "inherited", Some(&root), &root, 1);
    }
    assert!(case.root().join("concurrent-release").exists());
    let report = children_json(&case, &root, 0, 2);
    assert!(
        report["children"]
            .as_array()
            .unwrap()
            .iter()
            .all(|row| row["status"] == "process_succeeded")
    );
    check_lineage_processes(&case, 3);
}

const MANAGED_ROLES: [&str; 3] = ["contributor_a", "contributor_b", "synthesis"];

fn managed_command(
    case: &Case,
    agent: Option<&str>,
    json: bool,
    execute: bool,
    seconds: u64,
) -> Command {
    let mut command = case.human_command(agent, execute);
    command
        .args([
            "--workers",
            "2",
            "--max-output-bytes",
            "131072",
            "--timeout-seconds",
        ])
        .arg(seconds.to_string())
        .env_remove("COVEN_MANAGED_EXPECT_EXE")
        .env("COVEN_JOB_FIXTURE_UNRELATED", "retained unrelated value");
    if json {
        command.arg("--json");
    }
    command
}

fn managed_raw(case: &Case, command: &mut Command) -> (ExitStatus, Vec<u8>, Vec<u8>) {
    let mut child = OwnedChild::spawn(command, case.root());
    let status = child.finish(20);
    (
        status,
        fs::read(case.root().join("cli.stdout")).unwrap(),
        fs::read(case.root().join("cli.stderr")).unwrap(),
    )
}

fn managed_json(case: &Case, command: &mut Command) -> (ExitStatus, Value) {
    let (status, stdout, stderr) = managed_raw(case, command);
    assert!(stderr.is_empty(), "{}", String::from_utf8_lossy(&stderr));
    let record: Value = serde_json::from_slice(&stdout)
        .unwrap_or_else(|error| panic!("{error}: {}", String::from_utf8_lossy(&stdout)));
    assert_eq!(
        record,
        record_at(Path::new(record["job_directory"].as_str().unwrap()))
    );
    assert!(record["answer"].is_object());
    assert!(!String::from_utf8_lossy(&stdout).contains("inert synthesis answer"));
    (status, record)
}

fn managed_root(case: &Case) -> PathBuf {
    let roots = case
        .jobs()
        .into_iter()
        .filter(|directory| {
            let value: Value =
                serde_json::from_slice(&fs::read(directory.join("running.json")).unwrap()).unwrap();
            value["record_kind"] == "managed_run"
        })
        .collect::<Vec<_>>();
    assert_eq!(roots.len(), 1);
    roots[0].clone()
}

fn managed_leaf(case: &Case, role: &str) -> PathBuf {
    PathBuf::from(fs::read_to_string(case.root().join(format!("managed-{role}.job"))).unwrap())
}

fn role<'a>(record: &'a Value, name: &str) -> &'a Value {
    record["workflow"]["roles"]
        .as_array()
        .unwrap()
        .iter()
        .find(|role| role["role"] == name)
        .unwrap()
}

fn managed_facts(case: &Case, record: &Value, leaves: usize) {
    let root = managed_root(case);
    assert!(!case.workspace().join(".coven").exists());
    assert_eq!(root.parent().unwrap(), case.store());
    assert_eq!(record["job_store"], case.store().to_str().unwrap());
    assert_eq!(record["job_directory"], root.to_str().unwrap());
    assert_eq!(record["record_kind"], "managed_run");
    assert_eq!(record["adapter"], "coven-managed-v1");
    assert_eq!(record["workflow"]["version"], 1);
    assert_eq!(record["workflow"]["kind"], "two_contributors_synthesis_v1");
    assert_eq!(record["workflow"]["workers"], 2);
    assert_eq!(record["workflow"]["max_direct_agent_jobs"], 3);
    assert_eq!(record["task_verification"], "not_performed");
    assert_eq!(record["lineage"]["association"], "root");
    assert_eq!(
        record["lineage"]["job_id"],
        root.file_name().unwrap().to_str().unwrap()
    );
    assert_eq!(
        record["lineage"]["root_job_id"],
        record["lineage"]["job_id"]
    );
    assert_eq!(record["lineage"]["parent_job_id"], Value::Null);
    assert_eq!(record["lineage"]["depth"], 0);
    for fabricated in ["process", "protocol", "session_id", "attempts"] {
        assert!(
            record.get(fabricated).is_none(),
            "coordinator fabricated {fabricated}"
        );
    }
    assert!(!root.join("fixture.pid").exists());
    for artifact in ["prompt.txt", "running.json", "result.json", "answer.txt"] {
        assert_eq!(
            fs::metadata(root.join(artifact)).unwrap().mode() & 0o777,
            0o600
        );
    }
    assert_eq!(record["coordinator"]["backend_quiescence"], "unknown");
    assert_eq!(
        record["coordinator"]["cleanup"]["all_started_cli_children_reaped"],
        true
    );
    assert!(record["coordinator"]["cleanup"]["all_started_cli_local_groups_absent"].is_boolean());
    assert_eq!(
        record["coordinator"]["cleanup"]["owned_cli_children_started"],
        leaves
    );
    assert_eq!(
        record["coordinator"]["cleanup"]["backend_quiescence"],
        "unknown"
    );
    assert_eq!(
        record["coordinator"]["cleanup"]["remote_cancellation_confirmed"],
        false
    );
    for confirmed in ["server_cleanup_confirmed", "remote_cancellation_confirmed"] {
        assert_eq!(record[confirmed], false);
        assert_eq!(record["coordinator"][confirmed], false);
    }
    assert_eq!(case.jobs().len(), leaves + 1);
    assert_eq!(
        fs::read_to_string(case.root().join("attempts"))
            .unwrap()
            .lines()
            .count(),
        leaves
    );
    let initial: Value =
        serde_json::from_slice(&fs::read(root.join("running.json")).unwrap()).unwrap();
    assert_eq!(initial["status"], "running");
    assert_eq!(initial["workflow"]["status"], "running");
    assert_eq!(initial["lineage"], record["lineage"]);
    for name in MANAGED_ROLES.iter().take(leaves) {
        let leaf = managed_leaf(case, name);
        check_association(case, &leaf, "inherited", Some(&root), &root, 1);
        for extension in ["prompt.txt", "stdout.json", "stderr.log"] {
            assert_eq!(
                fs::metadata(root.join(format!("{name}.{extension}")))
                    .unwrap()
                    .mode()
                    & 0o777,
                0o600
            );
        }
        for pid_file in ["fixture.pid", "owned-cli.pid"] {
            let pid: u32 = fs::read_to_string(leaf.join(pid_file))
                .unwrap()
                .parse()
                .unwrap();
            assert!(
                !Path::new("/proc").join(pid.to_string()).exists(),
                "owned managed process {pid} remains unreaped"
            );
        }
    }
}

fn no_synthesis(case: &Case, record: &Value) {
    assert!(!case.root().join("managed-synthesis.ready").exists());
    assert!(!managed_root(case).join("synthesis.prompt.txt").exists());
    assert_eq!(role(record, "synthesis")["status"], "not_started");
    assert_eq!(role(record, "synthesis")["job_id"], Value::Null);
}

#[test]
fn managed_success_overlaps_contributors_then_synthesizes_for_both_backends() {
    for agent in [None, Some("opencode")] {
        let case = Case::new("managed-success");
        let (status, record) =
            managed_json(&case, &mut managed_command(&case, agent, true, true, 10));
        assert!(status.success());
        managed_facts(&case, &record, 3);
        assert_eq!(record["status"], "managed_completed");
        assert_eq!(record["workflow"]["status"], "completed");
        assert_eq!(record["coordinator"]["outcome"], "completed");
        assert_eq!(record["answer"]["partial"], false);
        let root = managed_root(&case);
        let synthesis = managed_leaf(&case, "synthesis");
        assert_eq!(
            fs::read(root.join("answer.txt")).unwrap(),
            fs::read(synthesis.join("answer.txt")).unwrap()
        );
        let mut ids = Vec::new();
        for name in MANAGED_ROLES {
            let entry = role(&record, name);
            assert_eq!(entry["eligible"], true);
            assert_eq!(entry["status"], "completed");
            assert_eq!(entry["reason"], Value::Null);
            let leaf = managed_leaf(&case, name);
            assert_eq!(
                entry["answer_path"],
                leaf.join("answer.txt").to_str().unwrap()
            );
            assert_eq!(
                serde_json::from_slice::<Value>(
                    &fs::read(root.join(format!("{name}.stdout.json"))).unwrap()
                )
                .unwrap(),
                record_at(&leaf)
            );
            assert_eq!(
                fs::metadata(root.join(format!("{name}.prompt.txt")))
                    .unwrap()
                    .mode()
                    & 0o777,
                0o600
            );
            assert!(
                record_at(&leaf)["limits"]["timeout_seconds"]
                    .as_u64()
                    .unwrap()
                    < 10
            );
            ids.push(entry["job_id"].as_str().unwrap());
        }
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), 3);
        let before = owned_snapshot(&case.store());
        let children = children_json(&case, &root, 0, 3);
        assert!(
            children["children"]
                .as_array()
                .unwrap()
                .iter()
                .all(|child| child["status"] == "process_succeeded")
        );
        assert_eq!(owned_snapshot(&case.store()), before);
    }
}

#[test]
fn managed_contributor_failure_preserves_successful_peer_without_synthesis() {
    let case = Case::new("managed-contributor-fail");
    let (status, record) = managed_json(&case, &mut managed_command(&case, None, true, true, 10));
    assert_eq!(status.code(), Some(1));
    managed_facts(&case, &record, 2);
    no_synthesis(&case, &record);
    assert_eq!(record["status"], "managed_partial");
    assert_eq!(record["coordinator"]["outcome"], "completed");
    assert_eq!(
        role(&record, "contributor_a")["reason"],
        "owned_cli_not_completed"
    );
    assert_eq!(role(&record, "contributor_b")["eligible"], true);
    assert_eq!(
        record_at(&managed_leaf(&case, "contributor_a"))["process"]["exit_code"],
        7
    );
    assert_eq!(
        record_at(&managed_leaf(&case, "contributor_b"))["status"],
        "process_succeeded"
    );
    let answer = fs::read_to_string(managed_root(&case).join("answer.txt")).unwrap();
    for name in ["contributor_a", "contributor_b"] {
        let leaf = managed_leaf(&case, name);
        assert_eq!(
            fs::read(leaf.join("answer.txt")).unwrap(),
            fs::read(leaf.join("fixture-answer.raw")).unwrap()
        );
        assert!(answer.contains(leaf.join("answer.txt").to_str().unwrap()));
    }
}

#[test]
fn managed_oversized_contribution_is_retained_without_synthesis_or_truncation() {
    let case = Case::new("managed-contribution-over");
    let (status, record) = managed_json(&case, &mut managed_command(&case, None, true, true, 10));
    assert_eq!(status.code(), Some(1));
    managed_facts(&case, &record, 2);
    no_synthesis(&case, &record);
    let entry = role(&record, "contributor_a");
    assert_eq!(entry["reason"], "answer_over_budget");
    assert_eq!(entry["answer_bytes"], 24577);
    assert_eq!(entry["eligible"], false);
    let child = managed_leaf(&case, "contributor_a");
    assert_eq!(record_at(&child)["status"], "process_succeeded");
    assert_eq!(
        fs::read(child.join("answer.txt")).unwrap(),
        vec![b'x'; 24577]
    );
    assert!(
        fs::read_to_string(managed_root(&case).join("answer.txt"))
            .unwrap()
            .contains(child.join("answer.txt").to_str().unwrap())
    );
}

#[test]
fn managed_maximum_utf8_task_and_contributions_reach_synthesis_verbatim() {
    let case = Case::new("managed-budget");
    let task = "\u{e9}".repeat(4096);
    fs::write(case.root().join("prompt -- literal.txt"), &task).unwrap();
    let (status, record) = managed_json(&case, &mut managed_command(&case, None, true, true, 10));
    assert!(status.success());
    managed_facts(&case, &record, 3);
    let root = managed_root(&case);
    let prompt = fs::read(root.join("synthesis.prompt.txt")).unwrap();
    assert!(prompt.len() <= 65536);
    assert!(prompt.starts_with(b"Managed role: synthesis\n"));
    let first_header = b"original_task UTF8_BYTES ";
    let mut offset = prompt
        .windows(first_header.len())
        .position(|bytes| bytes == first_header)
        .unwrap();
    for (name, expected) in [
        ("original_task", task.as_bytes().to_vec()),
        (
            "contributor_a",
            fs::read(managed_leaf(&case, "contributor_a").join("answer.txt")).unwrap(),
        ),
        (
            "contributor_b",
            fs::read(managed_leaf(&case, "contributor_b").join("answer.txt")).unwrap(),
        ),
    ] {
        let header = format!("{name} UTF8_BYTES {}\n", expected.len());
        assert!(prompt[offset..].starts_with(header.as_bytes()));
        offset += header.len();
        assert_eq!(&prompt[offset..offset + expected.len()], expected);
        offset += expected.len();
        assert_eq!(prompt[offset], b'\n');
        offset += 1;
    }
    assert_eq!(offset, prompt.len());
    for name in ["contributor_a", "contributor_b"] {
        assert_eq!(role(&record, name)["answer_bytes"], 24576);
    }
    let synthesis_seconds =
        record_at(&managed_leaf(&case, "synthesis"))["limits"]["timeout_seconds"]
            .as_u64()
            .unwrap();
    for name in ["contributor_a", "contributor_b"] {
        assert!(
            synthesis_seconds
                < record_at(&managed_leaf(&case, name))["limits"]["timeout_seconds"]
                    .as_u64()
                    .unwrap()
        );
    }
}

#[test]
fn managed_task_and_workers_limits_fail_before_storage_while_single_job_limit_stays() {
    let case = Case::new("managed-success");
    for workers in ["0", "3"] {
        let mut command = case.default_command(true);
        command.args(["--workers", workers]);
        let (status, _, stderr) = case.run(&mut command);
        assert_eq!(status.code(), Some(2));
        assert!(!stderr.is_empty());
        case.no_job_data();
        assert!(!case.root().join("attempts").exists());
    }
    fs::write(case.root().join("prompt -- literal.txt"), vec![b't'; 8193]).unwrap();
    for execute in [false, true] {
        let (status, stdout, stderr) =
            managed_raw(&case, &mut managed_command(&case, None, true, execute, 10));
        assert_eq!(status.code(), Some(1));
        assert!(stdout.is_empty());
        assert!(String::from_utf8_lossy(&stderr).contains("job_managed_prompt_too_large"));
        case.no_job_data();
        assert!(!case.root().join("attempts").exists());
    }
    fs::write(case.root().join("prompt -- literal.txt"), vec![b't'; 65536]).unwrap();
    let mut command = case.default_command(false);
    command.args(["--workers", "1"]);
    let (status, stdout, stderr) = case.run(&mut command);
    assert!(status.success() && stderr.is_empty());
    let record: Value = serde_json::from_slice(&stdout).unwrap();
    assert_eq!(record["prompt"]["bytes"], 65536);
    assert_eq!(record["status"], "preflight");
    assert!(record.get("record_kind").is_none());
    case.no_job_data();
    assert!(!case.root().join("attempts").exists());
}

#[test]
fn managed_synthesis_failure_or_over_budget_preserves_all_leaf_answers() {
    for mode in ["managed-synthesis-fail", "managed-synthesis-over"] {
        let case = Case::new(mode);
        let (status, record) =
            managed_json(&case, &mut managed_command(&case, None, true, true, 10));
        assert_eq!(status.code(), Some(1));
        managed_facts(&case, &record, 3);
        assert_eq!(record["status"], "managed_partial");
        assert_eq!(record["coordinator"]["outcome"], "completed");
        for name in ["contributor_a", "contributor_b"] {
            assert_eq!(role(&record, name)["eligible"], true);
        }
        assert_eq!(
            role(&record, "synthesis")["reason"],
            if mode.ends_with("over") {
                "answer_over_budget"
            } else {
                "owned_cli_not_completed"
            }
        );
        let answer = fs::read_to_string(managed_root(&case).join("answer.txt")).unwrap();
        for name in MANAGED_ROLES {
            let leaf = managed_leaf(&case, name);
            assert_eq!(
                fs::read(leaf.join("answer.txt")).unwrap(),
                fs::read(leaf.join("fixture-answer.raw")).unwrap()
            );
            assert!(answer.contains(leaf.join("answer.txt").to_str().unwrap()));
        }
        if mode.ends_with("fail") {
            assert!(answer.contains("inert synthesis answer\nsecond line"));
        }
        assert_eq!(record["answer"]["partial"], true);
    }
}

#[test]
fn managed_original_root_deadline_stops_held_contributors_without_synthesis() {
    let case = Case::new("managed-timeout");
    let started = Instant::now();
    let (status, record) = managed_json(&case, &mut managed_command(&case, None, true, true, 3));
    assert_eq!(status.code(), Some(1));
    assert!(
        started.elapsed() >= Duration::from_secs(3) && started.elapsed() < Duration::from_secs(15)
    );
    managed_facts(&case, &record, 2);
    no_synthesis(&case, &record);
    assert_eq!(record["status"], "managed_timed_out");
    assert_eq!(record["workflow"]["status"], "timed_out");
    assert_eq!(record["coordinator"]["outcome"], "timed_out");
    for name in ["contributor_a", "contributor_b"] {
        assert!(case.root().join(format!("managed-{name}.ready")).exists());
        assert!(
            record_at(&managed_leaf(&case, name))["limits"]["timeout_seconds"]
                .as_u64()
                .unwrap()
                < 3
        );
    }
}

#[test]
fn managed_sigint_and_sigterm_cancel_active_contributors_and_reap_owned_processes() {
    for signal in [libc::SIGINT, libc::SIGTERM] {
        let case = Case::new("managed-hold");
        let mut child = OwnedChild::spawn(
            &mut managed_command(&case, None, true, true, 10),
            case.root(),
        );
        let deadline = Instant::now() + Duration::from_secs(6);
        while !case.root().join("managed-contributor_a.ready").exists()
            || !case.root().join("managed-contributor_b.ready").exists()
        {
            assert!(Instant::now() < deadline && child.child.try_wait().unwrap().is_none());
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(unsafe { libc::kill(child.child.id() as i32, signal) }, 0);
        assert_eq!(child.finish(15).code(), Some(1));
        let record: Value =
            serde_json::from_slice(&fs::read(case.root().join("cli.stdout")).unwrap()).unwrap();
        assert!(fs::read(case.root().join("cli.stderr")).unwrap().is_empty());
        assert_eq!(record, record_at(&managed_root(&case)));
        managed_facts(&case, &record, 2);
        no_synthesis(&case, &record);
        assert_eq!(record["status"], "managed_cancelled");
        assert_eq!(record["workflow"]["status"], "cancelled");
        assert_eq!(record["coordinator"]["outcome"], "cancelled");
    }
}

#[test]
fn managed_protocol_failure_and_zero_exit_prompt_tampering_are_not_qualified() {
    for (mode, reason) in [
        ("managed-malformed", "answer_empty"),
        ("managed-initial-tamper", "child_initial_final_mismatch"),
    ] {
        let case = Case::new(mode);
        let (status, record) =
            managed_json(&case, &mut managed_command(&case, None, true, true, 10));
        assert_eq!(status.code(), Some(1));
        managed_facts(&case, &record, 2);
        no_synthesis(&case, &record);
        assert_eq!(record["status"], "managed_partial");
        assert_eq!(role(&record, "contributor_a")["reason"], reason);
        assert_eq!(role(&record, "contributor_b")["eligible"], true);
        let leaf = record_at(&managed_leaf(&case, "contributor_a"));
        assert_eq!(leaf["process"]["exit_code"], 0);
        if mode.ends_with("tamper") {
            assert_eq!(leaf["status"], "process_succeeded");
            assert_eq!(leaf["cli_exit_code"], 0);
            assert_eq!(role(&record, "contributor_a")["owned_cli"]["exit_code"], 0);
            assert_eq!(
                serde_json::from_slice::<Value>(
                    &fs::read(managed_root(&case).join("contributor_a.stdout.json")).unwrap()
                )
                .unwrap(),
                leaf
            );
        }
    }
}

#[test]
fn managed_final_root_persistence_failure_never_reports_success_or_retries() {
    let case = Case::new("managed-persist");
    let (status, stdout, stderr) =
        managed_raw(&case, &mut managed_command(&case, None, true, true, 10));
    assert!(!status.success());
    assert!(stdout.is_empty());
    assert!(String::from_utf8_lossy(&stderr).contains("job_final_persist_failed"));
    let root = managed_root(&case);
    assert!(root.join("result.pending").is_dir());
    assert_eq!(
        fs::read(root.join("result.json")).unwrap(),
        fs::read(root.join("running.json")).unwrap()
    );
    assert_eq!(record_at(&root)["status"], "running");
    assert_eq!(
        fs::read(root.join("answer.txt")).unwrap(),
        fs::read(managed_leaf(&case, "synthesis").join("answer.txt")).unwrap()
    );
    let query = children_json(&case, &root, 0, 3);
    assert!(
        query["children"]
            .as_array()
            .unwrap()
            .iter()
            .all(|child| child["status"] == "process_succeeded")
    );
    assert_eq!(
        fs::read_to_string(case.root().join("attempts"))
            .unwrap()
            .lines()
            .count(),
        3
    );
    assert_eq!(case.jobs().len(), 4);
    for name in MANAGED_ROLES {
        let leaf = managed_leaf(&case, name);
        for file in ["fixture.pid", "owned-cli.pid"] {
            let pid: u32 = fs::read_to_string(leaf.join(file))
                .unwrap()
                .parse()
                .unwrap();
            assert!(!Path::new("/proc").join(pid.to_string()).exists());
        }
    }
}

#[test]
fn managed_human_run_show_and_dry_run_report_a_local_coordinator_truthfully() {
    let preview = Case::new("managed-success");
    for json in [false, true] {
        let (status, stdout, stderr) = managed_raw(
            &preview,
            &mut managed_command(&preview, None, json, false, 10),
        );
        assert!(status.success() && stderr.is_empty());
        if json {
            let record: Value = serde_json::from_slice(&stdout).unwrap();
            assert_eq!(record["status"], "preflight");
            assert_eq!(record["workflow"]["status"], "planned");
            assert_eq!(record["workflow"]["workers"], 2);
            assert_eq!(record["limits"]["managed_task_bytes"], 8192);
            assert_eq!(record["limits"]["answer_bytes"], 24576);
            assert!(record.get("process").is_none() && record.get("protocol").is_none());
        } else {
            let text = String::from_utf8(stdout).unwrap();
            assert!(
                text.contains("Managed run dry run")
                    && text.contains("2 parallel contributors, then 1 synthesis")
            );
            assert!(text.contains("8 KiB") && text.contains("24 KiB") && text.contains("64 KiB"));
            assert!(text.contains("No agent started; no job data created."));
            terminal_safe(&text);
        }
        preview.no_job_data();
        assert!(!preview.root().join("attempts").exists());
    }
    let case = Case::new("managed-success");
    let (status, stdout, stderr) =
        managed_raw(&case, &mut managed_command(&case, None, false, true, 10));
    assert!(status.success());
    let human = String::from_utf8(stdout).unwrap();
    assert!(human.starts_with("Managed run\n"));
    assert!(human.contains("Status: managed workflow completed"));
    assert!(human.contains("Coordinator outcome (recorded): completed"));
    assert!(human.contains("Managed synthesis answer:\ninert synthesis answer\nsecond line"));
    assert!(!human.contains("Model: not recorded") && !human.contains("Agent process started."));
    assert!(human.contains("not enforced") && human.contains("Task verification: not performed."));
    terminal_safe(&human);
    terminal_safe(std::str::from_utf8(&stderr).unwrap());
    let root = managed_root(&case);
    let record = record_at(&root);
    managed_facts(&case, &record, 3);
    let before = owned_snapshot(&case.store());
    for json in [false, true] {
        let mut show = Command::new(env!("CARGO_BIN_EXE_coven"));
        show.args(["job", "show"])
            .arg(&root)
            .env("PATH", case.root().join("no-agents"));
        if json {
            show.arg("--json");
        }
        let (status, stdout, stderr) = case.run(&mut show);
        assert!(status.success() && stderr.is_empty());
        if json {
            assert_eq!(serde_json::from_slice::<Value>(&stdout).unwrap(), record);
        } else {
            assert_eq!(String::from_utf8(stdout).unwrap(), human);
        }
        assert_eq!(owned_snapshot(&case.store()), before);
    }
}

#[test]
fn managed_relative_and_empty_path_entries_resolve_from_original_launcher_cwd() {
    for relative in [true, false] {
        let case = Case::new("managed-success");
        let launcher = case.root().join("private launcher");
        fs::create_dir(&launcher).unwrap();
        let (expected, shadow, path) = if relative {
            fs::create_dir(launcher.join("bin")).unwrap();
            fs::create_dir(case.workspace().join("bin")).unwrap();
            (
                launcher.join("bin/djinn"),
                case.workspace().join("bin/djinn"),
                "bin:/usr/bin",
            )
        } else {
            (
                launcher.join("djinn"),
                case.workspace().join("djinn"),
                ":/usr/bin",
            )
        };
        fs::copy(&case.executable, &expected).unwrap();
        fs::copy(&case.executable, &shadow).unwrap();
        let mut command = managed_command(&case, None, true, true, 10);
        command
            .current_dir(&launcher)
            .env("PATH", path)
            .env("COVEN_MANAGED_EXPECT_EXE", &expected);
        let (status, record) = managed_json(&case, &mut command);
        assert!(status.success());
        managed_facts(&case, &record, 3);
        assert_eq!(
            record["backend_preflight"]["executable"],
            expected.to_str().unwrap()
        );
        assert_eq!(record["cwd"], launcher.to_str().unwrap());
        assert_eq!(
            record["coordinator"]["invocation_cwd"],
            launcher.to_str().unwrap()
        );
        assert_eq!(
            record["backend_preflight"]["agent_cwd"],
            case.workspace().to_str().unwrap()
        );
        assert!(!case.root().join("shadow-backend-started").exists());
        for name in MANAGED_ROLES {
            let leaf = record_at(&managed_leaf(&case, name));
            assert_eq!(leaf["cwd"], case.workspace().to_str().unwrap());
            assert_eq!(leaf["executable"], expected.to_str().unwrap());
            assert_eq!(
                fs::read_to_string(case.root().join(format!("managed-{name}.exe"))).unwrap(),
                expected.to_str().unwrap()
            );
        }
    }
}

fn store_cli(case: &Case, data_home: &Path, args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_coven"));
    command
        .arg("job")
        .args(args)
        .current_dir(case.root())
        .env("XDG_DATA_HOME", data_home)
        .env("PATH", case.root().join("no-agents"));
    command
}

fn store_json(case: &Case, command: &mut Command, code: i32) -> Value {
    let (status, stdout, stderr) = case.run(command);
    assert_eq!(
        status.code(),
        Some(code),
        "{}",
        String::from_utf8_lossy(&stderr)
    );
    assert!(stderr.is_empty(), "{}", String::from_utf8_lossy(&stderr));
    serde_json::from_slice(&stdout).unwrap()
}

// Static, provider-free catalog/history data. The logical workspace need not
// exist; all physical writes stay under the supplied owned directory.
fn agent_history(directory: &Path, workspace: &Path, parent: Option<&str>, failed: bool) -> Value {
    use sha2::{Digest, Sha256};
    use std::os::unix::fs::PermissionsExt;
    private_tree(directory);
    let id = directory.file_name().unwrap().to_str().unwrap();
    let mut last = serde_json::json!({
        "schema_version":1,"workspace":workspace,"cwd":workspace,"job_directory":directory,
        "task_verification":"not_performed","agent":"djinn","adapter":"djinn-folder-session-v1",
        "created_at_unix_seconds":100,"started_at_unix_seconds":110,"finished_at_unix_seconds":149,
        "status":if failed {"not_completed"} else {"process_succeeded"},"attempts":1,
        "cli_exit_code":if failed {1} else {0},
        "prompt":{"bytes":5,"sha256":format!("{:x}",Sha256::digest(b"task\n"))},
        "lineage":{"version":1,"basis":"unauthenticated","association":if parent.is_some(){"inherited"}else{"root"},
            "job_id":id,"parent_job_id":parent,"root_job_id":parent.unwrap_or(id),"depth":usize::from(parent.is_some()),
            "diagnostic":null,"propagation":{"status":"ready","diagnostic":null}},
        "process":{"outcome":"exited","exit_code":if failed {7}else{0},"process_succeeded":!failed,"child_reaped":true,
            "server_cleanup_confirmed":false,"remote_cancellation_confirmed":false},
        "protocol":{"valid":true,"complete":true,"errors":[],"backend_error":false,"model":"catalog-model"},
        "output":{"complete":true},"answer":{"available":true,"bytes":7,"partial":failed,"truncated":false},
        "artifacts":{"answer":directory.join("answer.txt"),"prompt":directory.join("prompt.txt")}
    });
    // Historical raw locators are deliberately independent of physical storage.
    last["job_directory"] = serde_json::json!(workspace.join(".coven/jobs").join(id));
    let mut first = last.clone();
    first["status"] = serde_json::json!("running");
    for key in [
        "finished_at_unix_seconds",
        "process",
        "protocol",
        "output",
        "answer",
        "cli_exit_code",
    ] {
        first.as_object_mut().unwrap().remove(key);
    }
    for (name, bytes) in [
        ("running.json", serde_json::to_vec_pretty(&first).unwrap()),
        ("result.json", serde_json::to_vec_pretty(&last).unwrap()),
        ("answer.txt", b"answer\n".to_vec()),
        ("prompt.txt", b"task\n".to_vec()),
    ] {
        let path = directory.join(name);
        fs::write(&path, bytes).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
    }
    last
}

fn copy_owned_history(source: &Path, destination: &Path, old_store: &Path, legacy: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let meta = fs::symlink_metadata(source).unwrap();
    assert!(!meta.file_type().is_symlink());
    if meta.is_dir() {
        fs::create_dir(destination).unwrap();
        for entry in fs::read_dir(source).unwrap() {
            let path = entry.unwrap().path();
            copy_owned_history(
                &path,
                &destination.join(path.file_name().unwrap()),
                old_store,
                legacy,
            );
        }
    } else {
        assert!(meta.is_file());
        let bytes = fs::read(source).unwrap();
        let bytes = if source
            .extension()
            .is_some_and(|extension| extension == "json")
        {
            let mut value: Value = serde_json::from_slice(&bytes).unwrap();
            rebase_fixture_json(&mut value, old_store, legacy);
            serde_json::to_vec_pretty(&value).unwrap()
        } else {
            bytes
        };
        fs::write(destination, bytes).unwrap();
    }
    fs::set_permissions(destination, fs::Permissions::from_mode(meta.mode() & 0o777)).unwrap();
}

fn rebase_fixture_json(value: &mut Value, old_store: &Path, legacy: &Path) {
    match value {
        Value::String(text) => {
            *text = text.replace(old_store.to_str().unwrap(), legacy.to_str().unwrap())
        }
        Value::Array(values) => {
            for value in values {
                rebase_fixture_json(value, old_store, legacy);
            }
        }
        Value::Object(values) => {
            values.remove("job_store");
            for value in values.values_mut() {
                rebase_fixture_json(value, old_store, legacy);
            }
        }
        _ => {}
    }
}

fn epoch_tree(root: &Path) {
    let mut paths = vec![root.to_path_buf()];
    for entry in fs::read_dir(root).unwrap() {
        let path = entry.unwrap().path();
        if fs::symlink_metadata(&path).unwrap().is_dir() {
            epoch_tree(&path);
        } else {
            paths.push(path);
        }
    }
    for path in paths {
        let path = CString::new(path.as_os_str().as_bytes()).unwrap();
        let times = [libc::timespec {
            tv_sec: 149,
            tv_nsec: 123456789,
        }; 2];
        assert_eq!(
            unsafe {
                libc::utimensat(
                    libc::AT_FDCWD,
                    path.as_ptr(),
                    times.as_ptr(),
                    libc::AT_SYMLINK_NOFOLLOW,
                )
            },
            0
        );
    }
}

fn migration_json(case: &Case, data_home: &Path, dry_run: bool, code: i32) -> Value {
    let mut command = store_cli(case, data_home, &["migrate"]);
    command.arg(case.workspace()).arg("--json");
    if dry_run {
        command.arg("--dry-run");
    }
    let report = store_json(case, &mut command, code);
    assert_eq!(report["contract"], "coven.job-migration.v1");
    assert_eq!(
        report["root"],
        data_home.join("coven/jobs").to_str().unwrap()
    );
    assert_eq!(report["workspace"], case.workspace().to_str().unwrap());
    assert_eq!(report["dry_run"], dry_run);
    assert_eq!(report["inspection"]["suggested_exit_code"], code);
    report
}

#[test]
fn optional_workspace_uses_invocation_cwd_and_central_store_without_project_writes() {
    let case = Case::new("djinn-happy");
    let before = owned_snapshot(&case.workspace());
    let mut command = Command::new(env!("CARGO_BIN_EXE_coven"));
    command
        .args(["job", "run", "--json", "--prompt-file"])
        .arg(case.root().join("prompt -- literal.txt"))
        .current_dir(case.workspace())
        .env("XDG_DATA_HOME", case.data_home())
        .env("PATH", case.executable.parent().unwrap())
        .env("COVEN_JOB_FIXTURE", case.root())
        .env_remove("COVEN_JOB_CONTEXT");
    let mut preview = command;
    preview.arg("--dry-run");
    let report = store_json(&case, &mut preview, 0);
    assert_eq!(report["workspace"], case.workspace().to_str().unwrap());
    assert_eq!(report["job_store"], case.store().to_str().unwrap());
    case.no_job_data();
    assert_eq!(owned_snapshot(&case.workspace()), before);
    // Build the actual invocation separately; no positional workspace operand.
    let mut actual = Command::new(env!("CARGO_BIN_EXE_coven"));
    actual
        .args(["job", "run", "--json", "--prompt-file"])
        .arg(case.root().join("prompt -- literal.txt"))
        .current_dir(case.workspace())
        .env("PATH", case.executable.parent().unwrap())
        .env("COVEN_JOB_FIXTURE", case.root())
        .env_remove("COVEN_JOB_CONTEXT");
    let record = store_json(&case, &mut actual, 0);
    assert_eq!(record["workspace"], case.workspace().to_str().unwrap());
    assert_eq!(record["cwd"], case.workspace().to_str().unwrap());
    assert_eq!(record["job_directory"], case.job().to_str().unwrap());
    assert_eq!(record["job_store"], case.store().to_str().unwrap());
    assert_eq!(record, record_at(&case.job()));
    assert_eq!(owned_snapshot(&case.workspace()), before);
    case.once();
}

#[test]
fn catalog_is_metadata_only_across_workspaces_and_ids_survive_deleted_workspace() {
    let case = Case::new("happy");
    let other = case.root().join("other deleted workspace");
    fs::create_dir(&other).unwrap();
    let a = agent_history(&case.store().join("job-a"), &case.workspace(), None, false);
    let b = agent_history(
        &case.store().join("job-b"),
        &case.workspace(),
        Some("job-a"),
        true,
    );
    let c = agent_history(&case.store().join("job-c"), &other, None, false);
    fs::remove_dir_all(case.workspace()).unwrap();
    fs::remove_dir(&other).unwrap();
    for job in case.jobs() {
        for artifact in ["prompt.txt", "answer.txt"] {
            fs::remove_file(job.join(artifact)).unwrap();
            let path = CString::new(job.join(artifact).as_os_str().as_bytes()).unwrap();
            assert_eq!(unsafe { libc::mkfifo(path.as_ptr(), 0o600) }, 0);
        }
    }
    let before = owned_snapshot(&case.store());
    let data_home_before = owned_snapshot(&case.data_home());
    let caller_cwd = std::env::current_dir().unwrap();
    let list = store_json(
        &case,
        &mut store_cli(&case, &case.data_home(), &["list", "--json"]),
        0,
    );
    assert_eq!(list["contract"], "coven.job-list.v1");
    assert_eq!(list["total"], 3);
    assert_eq!(list["observed_total"], 3);
    assert_eq!(list["coverage"]["complete"], true);
    assert_eq!(list["inspection"]["partial"], false);
    assert_eq!(list["jobs"].as_array().unwrap().len(), 3);
    for (id, original) in [("job-a", &a), ("job-b", &b), ("job-c", &c)] {
        let row = list["jobs"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["id"] == id)
            .unwrap();
        assert_eq!(row["workspace_data"], original["workspace"]);
        assert_eq!(row["location"], case.store().join(id).to_str().unwrap());
        assert_eq!(row["status"], original["status"]);
        assert_eq!(row["model"], "catalog-model");
        assert_eq!(row["kind"], "agent_run");
        assert_eq!(row["created_at_unix_seconds"], 100);
        assert_eq!(row["duration_seconds"], 39);
        assert_eq!(row["parent_id"], original["lineage"]["parent_job_id"]);
        assert_eq!(
            store_json(
                &case,
                &mut store_cli(&case, &case.data_home(), &["show", id, "--json"]),
                0
            ),
            *original
        );
        let relative = format!("coven/jobs/{id}");
        for reference in [
            id.to_owned(),
            case.store().join(id).to_str().unwrap().to_owned(),
            relative.clone(),
            format!("./{relative}"),
        ] {
            let mut command = store_cli(&case, &case.data_home(), &["show", &reference, "--json"]);
            command.current_dir(case.data_home());
            assert_eq!(store_json(&case, &mut command, 0), *original);
        }
    }
    let children = store_json(
        &case,
        &mut store_cli(&case, &case.data_home(), &["children", "job-a", "--json"]),
        0,
    );
    assert_eq!(children["children"].as_array().unwrap().len(), 1);
    assert_eq!(children["children"][0]["job_id"], "job-b");
    assert_eq!(children["children"][0]["status"], "not_completed");
    for (id, expected_count) in [("job-a", 1), ("job-c", 0)] {
        let expected = if id == "job-a" {
            children.clone()
        } else {
            store_json(
                &case,
                &mut store_cli(&case, &case.data_home(), &["children", id, "--json"]),
                0,
            )
        };
        assert_eq!(expected["counts"]["children"], expected_count);
        assert_eq!(expected["inspection"]["complete"], true);
        let relative = format!("coven/jobs/{id}");
        for reference in [
            id.to_owned(),
            case.store().join(id).to_str().unwrap().to_owned(),
            relative.clone(),
            format!("./{relative}"),
        ] {
            let mut command = store_cli(
                &case,
                &case.data_home(),
                &["children", &reference, "--json"],
            );
            command.current_dir(case.data_home());
            assert_eq!(store_json(&case, &mut command, 0), expected);
        }
    }
    assert_eq!(owned_snapshot(&case.data_home()), data_home_before);
    assert_eq!(std::env::current_dir().unwrap(), caller_cwd);
    assert_eq!(owned_snapshot(&case.store()), before);
    assert!(!case.workspace().exists() && !other.exists());
    assert!(!case.root().join("attempts").exists());
}

#[test]
fn catalog_missing_root_limits_and_unknown_records_never_claim_false_complete_data() {
    let case = Case::new("happy");
    let empty = store_json(
        &case,
        &mut store_cli(&case, &case.data_home(), &["list", "--json"]),
        0,
    );
    assert_eq!(empty["total"], 0);
    assert_eq!(empty["limit"], 50);
    assert_eq!(empty["root"], case.store().to_str().unwrap());
    assert_eq!(empty["jobs"], serde_json::json!([]));
    assert_eq!(empty["has_more"], false);
    assert_eq!(empty["coverage"]["complete"], true);
    assert_eq!(empty["inspection"]["partial"], false);
    assert!(!case.data_home().exists());
    for limit in ["0", "257"] {
        let (status, _, stderr) = case.run(&mut store_cli(
            &case,
            &case.data_home(),
            &["list", "--limit", limit, "--json"],
        ));
        assert_eq!(status.code(), Some(2));
        assert!(!stderr.is_empty());
        assert!(!case.data_home().exists());
    }
    let bad = case.store().join("job-bad");
    agent_history(&bad, &case.workspace(), None, false);
    fs::write(bad.join("result.json"), b"{bad").unwrap();
    let running = case.store().join("job-running");
    agent_history(&running, &case.workspace(), None, false);
    fs::remove_file(running.join("result.json")).unwrap();
    let before = owned_snapshot(&case.store());
    let report = store_json(
        &case,
        &mut store_cli(
            &case,
            &case.data_home(),
            &["list", "--json", "--limit", "1"],
        ),
        1,
    );
    assert_eq!(report["total"], 2);
    assert_eq!(report["has_more"], true);
    assert_eq!(report["coverage"]["complete"], true);
    assert_eq!(report["inspection"]["partial"], true);
    assert_eq!(report["jobs"].as_array().unwrap().len(), 1);
    let all = store_json(
        &case,
        &mut store_cli(&case, &case.data_home(), &["list", "--json"]),
        1,
    );
    assert!(
        all["jobs"]
            .as_array()
            .unwrap()
            .iter()
            .all(|row| row["status"] == "unknown" && row["diagnostic"].is_string())
    );
    let fallback = all["jobs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == "job-running")
        .unwrap();
    assert_eq!(fallback["recorded_status"], "running");
    assert_eq!(
        fallback["diagnostic"],
        "job_result_missing_running_fallback"
    );
    assert_eq!(owned_snapshot(&case.store()), before);
    assert!(!case.root().join("attempts").exists());
}

#[test]
fn catalog_cli_pretty_json_and_terminal_lf_fit_the_actual_one_mib_output_cap() {
    use std::os::unix::fs::PermissionsExt;
    let case = Case::new("happy");
    agent_history(
        &case.store().join("job-cap-000"),
        &case.workspace(),
        None,
        false,
    );
    let workspace_data = format!("/{}", "w".repeat(4095));
    let model_data = "m".repeat(1024);
    let mut record_bytes = 0;
    for index in 0..256 {
        let id = format!("job-cap-{index:03}");
        let directory = case.store().join(&id);
        if index != 0 {
            fs::create_dir(&directory).unwrap();
            fs::set_permissions(&directory, fs::Permissions::from_mode(0o700)).unwrap();
        }
        // Only projected metadata, well below each record/read budget. The long
        // absolute workspace is data, not a path to create or resolve on disk.
        let record = serde_json::json!({
            "schema_version":1,"task_verification":"not_performed",
            "workspace":workspace_data,"job_directory":directory,
            "status":"process_succeeded","agent":"djinn","protocol":{"model":model_data},
            "created_at_unix_seconds":100,"started_at_unix_seconds":110,"finished_at_unix_seconds":149
        });
        let bytes = serde_json::to_vec(&record).unwrap();
        record_bytes += bytes.len();
        fs::write(directory.join("result.json"), bytes).unwrap();
        fs::set_permissions(
            directory.join("result.json"),
            fs::Permissions::from_mode(0o600),
        )
        .unwrap();
    }
    assert!(record_bytes < 2 * 1024 * 1024);
    // A fixed-file metadata query must not try to consume either of these FIFOs.
    for name in ["prompt.txt", "answer.txt"] {
        let path = case.store().join("job-cap-000").join(name);
        fs::remove_file(&path).unwrap();
        let path = CString::new(path.as_os_str().as_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(path.as_ptr(), 0o600) }, 0);
    }
    let before = owned_snapshot(&case.store());
    let (status, stdout, stderr) = case.run(&mut store_cli(
        &case,
        &case.data_home(),
        &["list", "--limit", "256", "--json"],
    ));
    assert_eq!(status.code(), Some(1));
    assert!(stderr.is_empty());
    assert!(
        stdout.len() <= 1024 * 1024,
        "actual CLI framing exceeded cap: {} bytes",
        stdout.len()
    );
    assert_eq!(stdout.last(), Some(&b'\n'));
    let report: Value = serde_json::from_slice(&stdout).unwrap();
    let pretty = serde_json::to_vec_pretty(&report).unwrap();
    assert_eq!(&stdout[..stdout.len() - 1], pretty);
    assert_eq!(report["contract"], "coven.job-list.v1");
    assert_eq!(report["limits"]["serialized_bytes"], 1024 * 1024);
    assert_eq!(report["total"], 256);
    assert_eq!(report["observed_total"], 256);
    assert_eq!(report["coverage"]["complete"], true);
    assert_eq!(report["has_more"], true);
    assert_eq!(report["inspection"]["partial"], true);
    assert_eq!(report["inspection"]["suggested_exit_code"], 1);
    assert_eq!(
        report["inspection"]["diagnostics"],
        serde_json::json!(["job_list_output_limit"])
    );
    let rows = report["jobs"].as_array().unwrap();
    assert!(!rows.is_empty() && rows.len() < 256);
    assert!(rows.iter().all(|row| row["status"] == "process_succeeded"
        && row["diagnostic"].is_null()
        && row["workspace_data"] == workspace_data
        && row["model"] == model_data));
    assert_eq!(owned_snapshot(&case.store()), before);
    assert!(!case.root().join("attempts").exists());
}

#[test]
fn open_id_uses_mock_nvim_literal_argv_and_resolves_editor_before_changing_cwd() {
    let case = Case::new("happy");
    let data = case.root().join("editor data \"quoted\" ; $literal\n");
    let job = data.join("coven/jobs/job-editor");
    agent_history(&job, &case.workspace(), None, false);
    let launcher = case.root().join("editor launcher");
    fs::create_dir_all(launcher.join("bin")).unwrap();
    let editor = launcher.join("bin/nvim");
    fs::copy(&case.executable, &editor).unwrap();
    fs::create_dir(job.join("bin")).unwrap();
    fs::copy(&case.executable, job.join("bin/nvim")).unwrap();
    let log = case.root().join("editor argv.json");
    let before = owned_snapshot(&data);
    let mut command = store_cli(&case, &data, &["open", "job-editor"]);
    command
        .current_dir(&launcher)
        .env("PATH", "bin")
        .env("COVEN_EDITOR_FIXTURE_LOG", &log);
    let (status, stdout, stderr) = case.run(&mut command);
    assert!(status.success() && stdout.is_empty() && stderr.is_empty());
    let observed: Value = serde_json::from_slice(&fs::read(&log).unwrap()).unwrap();
    assert_eq!(observed["args"], serde_json::json!(["--", job]));
    assert_eq!(observed["cwd"], job.to_str().unwrap());
    assert_eq!(observed["executable"], editor.to_str().unwrap());
    fs::remove_file(&log).unwrap();
    let mut missing = store_cli(&case, &data, &["open", "job-missing"]);
    missing
        .env("PATH", launcher.join("bin"))
        .env("COVEN_EDITOR_FIXTURE_LOG", &log);
    assert_eq!(case.run(&mut missing).0.code(), Some(1));
    assert!(!log.exists());
    assert_eq!(owned_snapshot(&data), before);
    assert!(!case.root().join("attempts").exists());
}

#[test]
fn migration_moves_completed_managed_forest_opaquely_and_repeats_idempotently() {
    use sha2::{Digest, Sha256};
    use std::os::unix::fs::PermissionsExt;
    let case = Case::new("managed-success");
    let (status, completed) =
        managed_json(&case, &mut managed_command(&case, None, true, true, 10));
    assert!(status.success());
    managed_facts(&case, &completed, 3);
    assert_eq!(completed["coordinator"]["backend_quiescence"], "unknown");
    let root_id = managed_root(&case)
        .file_name()
        .unwrap()
        .to_str()
        .unwrap()
        .to_owned();
    let legacy = case.workspace().join(".coven/jobs");
    private_tree(&legacy);
    let jobs = case.jobs();
    for job in &jobs {
        copy_owned_history(
            job,
            &legacy.join(job.file_name().unwrap()),
            &case.store(),
            &legacy,
        );
    }
    let opaque_dir = legacy.join(&root_id).join("native-history");
    fs::create_dir(&opaque_dir).unwrap();
    let opaque = opaque_dir.join("events.jsonl");
    let raw = b"{\"opaque\":true}\nnot JSON\0\xff\n";
    fs::write(&opaque, raw).unwrap();
    fs::set_permissions(&opaque, fs::Permissions::from_mode(0o400)).unwrap();
    fs::hard_link(&opaque, opaque_dir.join("same-inode.jsonl")).unwrap();
    for job in &jobs {
        epoch_tree(&legacy.join(job.file_name().unwrap()));
    }
    let baselines = jobs
        .iter()
        .map(|job| {
            let id = job.file_name().unwrap().to_str().unwrap().to_owned();
            let snapshot = owned_snapshot(&legacy.join(&id));
            (id, snapshot)
        })
        .collect::<Vec<_>>();
    let original_store = owned_snapshot(&case.store());
    let before_preview = owned_snapshot(&legacy);
    let data = case.root().join("migrated jobs \"quoted\"");
    let selected = data.join("coven/jobs");
    let preview = migration_json(&case, &data, true, 0);
    assert_eq!(preview["counts"]["planned"], 4);
    assert_eq!(preview["applied"], false);
    let mut planned_ids = preview["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["id"].as_str().unwrap().to_owned())
        .collect::<Vec<_>>();
    let mut expected_ids = baselines
        .iter()
        .map(|(id, _)| id.clone())
        .collect::<Vec<_>>();
    planned_ids.sort();
    expected_ids.sort();
    assert_eq!(planned_ids, expected_ids);
    assert!(
        preview["entries"]
            .as_array()
            .unwrap()
            .iter()
            .all(|entry| entry["status"] == "planned"
                && entry["diagnostic"] == "terminal_local_history_eligible")
    );
    assert_eq!(owned_snapshot(&legacy), before_preview);
    assert!(!data.exists());
    let moved = migration_json(&case, &data, false, 0);
    assert_eq!(moved["counts"]["migrated"], 4);
    assert_eq!(moved["applied"], true);
    assert!(
        moved["entries"]
            .as_array()
            .unwrap()
            .iter()
            .all(|entry| entry["diagnostic"] == "opaque_rename_and_alias_durable")
    );
    for (id, baseline) in &baselines {
        let actual = selected.join(id);
        let alias = legacy.join(id);
        assert_eq!(fs::read_link(&alias).unwrap(), actual);
        assert_eq!(owned_snapshot(&actual), *baseline);
        for (path, _, _, _, _, _, bytes) in baseline {
            if let Some(bytes) = bytes {
                assert_eq!(
                    Sha256::digest(fs::read(actual.join(path)).unwrap()),
                    Sha256::digest(bytes)
                );
            }
        }
        let original = record_at(&alias);
        for reference in [
            id.clone(),
            actual.to_str().unwrap().to_owned(),
            alias.to_str().unwrap().to_owned(),
        ] {
            assert_eq!(
                store_json(
                    &case,
                    &mut store_cli(&case, &data, &["show", &reference, "--json"]),
                    0
                ),
                original
            );
        }
    }
    assert_eq!(
        fs::read(selected.join(&root_id).join("native-history/events.jsonl")).unwrap(),
        raw
    );
    assert_eq!(
        fs::metadata(selected.join(&root_id).join("native-history/events.jsonl"))
            .unwrap()
            .nlink(),
        2
    );
    let child_report = store_json(
        &case,
        &mut store_cli(&case, &data, &["children", &root_id, "--json"]),
        0,
    );
    assert_eq!(child_report["counts"]["children"], 3);
    assert!(
        child_report["children"]
            .as_array()
            .unwrap()
            .iter()
            .all(|child| child["status"] == "process_succeeded")
    );
    let list = store_json(&case, &mut store_cli(&case, &data, &["list", "--json"]), 0);
    assert_eq!(list["total"], 4);
    let managed = list["jobs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == root_id)
        .unwrap();
    assert_eq!(managed["kind"], "managed_run");
    assert_eq!(managed["model"], Value::Null);
    assert_eq!(managed["workers"], 2);
    let (status, stdout, stderr) = case.run(&mut store_cli(&case, &data, &["show", &root_id]));
    assert!(status.success() && stderr.is_empty());
    let human = String::from_utf8(stdout).unwrap();
    assert!(human.contains(&format!(
        "Job directory: {}\n",
        selected.join(&root_id).display()
    )));
    assert!(human.contains(&format!(
        "Retained answer: {}\n",
        selected.join(&root_id).join("answer.txt").display()
    )));
    assert_eq!(
        record_at(&selected.join(&root_id))["job_directory"],
        legacy.join(&root_id).to_str().unwrap()
    );
    let before_repeat = owned_snapshot(&selected);
    let repeated = migration_json(&case, &data, false, 0);
    assert_eq!(repeated["counts"]["already_present"], 4);
    assert_eq!(repeated["applied"], false);
    assert!(
        repeated["entries"]
            .as_array()
            .unwrap()
            .iter()
            .all(|entry| entry["diagnostic"] == "already_migrated")
    );
    assert_eq!(owned_snapshot(&selected), before_repeat);
    assert_eq!(owned_snapshot(&case.store()), original_store);
    assert_eq!(
        fs::read_to_string(case.root().join("attempts"))
            .unwrap()
            .lines()
            .count(),
        3
    );
}

#[test]
fn migration_preserves_legacy_without_lineage_and_does_not_backfill_tracking() {
    let case = Case::new("happy");
    let legacy = case.workspace().join(".coven/jobs/job-legacy");
    agent_history(&legacy, &case.workspace(), None, false);
    for file in ["running.json", "result.json"] {
        let path = legacy.join(file);
        let mut record: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        record.as_object_mut().unwrap().remove("lineage");
        fs::write(path, serde_json::to_vec_pretty(&record).unwrap()).unwrap();
    }
    let raw = fs::read(legacy.join("result.json")).unwrap();
    let original: Value = serde_json::from_slice(&raw).unwrap();
    assert_eq!(
        store_json(
            &case,
            &mut store_cli(
                &case,
                &case.data_home(),
                &["show", legacy.to_str().unwrap(), "--json"]
            ),
            0
        ),
        original
    );
    assert!(!case.store().exists());
    let preview = migration_json(&case, &case.data_home(), true, 0);
    assert_eq!(preview["counts"]["planned"], 1);
    assert!(!case.store().exists());
    assert_eq!(
        migration_json(&case, &case.data_home(), false, 0)["counts"]["migrated"],
        1
    );
    assert_eq!(
        fs::read(case.store().join("job-legacy/result.json")).unwrap(),
        raw
    );
    assert_eq!(
        store_json(
            &case,
            &mut store_cli(&case, &case.data_home(), &["show", "job-legacy", "--json"]),
            0
        ),
        original
    );
    let query = store_json(
        &case,
        &mut store_cli(
            &case,
            &case.data_home(),
            &["children", "job-legacy", "--json"],
        ),
        1,
    );
    assert_eq!(query["inspection"]["tracking_available"], false);
    assert!(
        query["inspection"]["reasons"]
            .as_array()
            .unwrap()
            .contains(&serde_json::json!("legacy_parent"))
    );
    assert!(
        record_at(&case.store().join("job-legacy"))
            .get("lineage")
            .is_none()
    );
    assert!(!case.root().join("attempts").exists());
}

#[test]
fn migration_collision_or_ambiguous_coordinator_blocks_the_entire_workspace_batch() {
    for variant in ["collision", "running", "unknown"] {
        let case = Case::new("happy");
        let legacy = case.workspace().join(".coven/jobs");
        let parent = if variant == "collision" {
            None
        } else {
            Some("job-b")
        };
        agent_history(&legacy.join("job-a"), &case.workspace(), parent, false);
        let mut b = agent_history(&legacy.join("job-b"), &case.workspace(), None, false);
        let code = if variant == "collision" {
            agent_history(
                &case.store().join("job-b"),
                &case.root().join("different workspace"),
                None,
                true,
            );
            "job_migration_id_collision"
        } else {
            b["record_kind"] = serde_json::json!("managed_run");
            b["adapter"] = serde_json::json!("coven-managed-v1");
            b["status"] = serde_json::json!(if variant == "running" {
                "running"
            } else {
                "managed_future"
            });
            if variant == "running" {
                b.as_object_mut()
                    .unwrap()
                    .remove("finished_at_unix_seconds");
            }
            let mut first = b.clone();
            first["status"] = serde_json::json!("running");
            first
                .as_object_mut()
                .unwrap()
                .remove("finished_at_unix_seconds");
            fs::write(
                legacy.join("job-b/running.json"),
                serde_json::to_vec(&first).unwrap(),
            )
            .unwrap();
            fs::write(
                legacy.join("job-b/result.json"),
                serde_json::to_vec(&b).unwrap(),
            )
            .unwrap();
            "job_migration_not_terminal"
        };
        let before = owned_snapshot(&legacy);
        let destination = case.store().exists().then(|| owned_snapshot(&case.store()));
        let report = migration_json(&case, &case.data_home(), false, 1);
        assert_eq!(report["applied"], false);
        assert_eq!(
            report["inspection"]["diagnostics"],
            serde_json::json!([code])
        );
        assert_eq!(report["entries"].as_array().unwrap().len(), 2);
        assert!(
            report["entries"]
                .as_array()
                .unwrap()
                .iter()
                .all(|entry| entry["diagnostic"] == code)
        );
        assert_eq!(owned_snapshot(&legacy), before);
        assert!(!case.store().join("job-a").exists());
        if let Some(before) = destination {
            assert_eq!(owned_snapshot(&case.store()), before);
        } else {
            assert!(!case.store().exists());
        }
        assert!(!case.root().join("attempts").exists());
    }
}

#[test]
fn selected_store_refuses_foreign_aliases_and_symlink_redirects_without_following_artifacts() {
    let case = Case::new("happy");
    let main = case.store().join("job-main");
    let mut record = agent_history(&main, &case.workspace(), None, false);
    let other_data = case.root().join("other namespace");
    let foreign = other_data.join("coven/jobs/job-foreign");
    agent_history(&foreign, &case.workspace(), None, false);
    let sentinel = case.root().join("untrusted answer.txt");
    fs::write(&sentinel, b"DO NOT LOAD EXTERNAL CONTENT").unwrap();
    record["artifacts"]["answer"] = serde_json::json!(sentinel);
    fs::write(
        main.join("result.json"),
        serde_json::to_vec(&record).unwrap(),
    )
    .unwrap();
    let legacy = case.workspace().join(".coven/jobs");
    private_tree(&legacy);
    let alias = legacy.join("job-foreign");
    std::os::unix::fs::symlink(&foreign, &alias).unwrap();
    let before_other = owned_snapshot(&other_data);
    let (status, stdout, _) = case.run(&mut store_cli(
        &case,
        &case.data_home(),
        &["show", alias.to_str().unwrap(), "--json"],
    ));
    assert_eq!(status.code(), Some(1));
    assert!(stdout.is_empty());
    let (status, stdout, stderr) = case.run(&mut store_cli(
        &case,
        &case.data_home(),
        &["show", "job-main"],
    ));
    assert!(status.success() && stderr.is_empty());
    let human = String::from_utf8(stdout).unwrap();
    assert!(human.contains("Answer:\nanswer\n"));
    assert!(!human.contains("DO NOT LOAD EXTERNAL CONTENT"));
    assert_eq!(
        store_json(
            &case,
            &mut store_cli(&case, &case.data_home(), &["show", "job-main", "--json"]),
            0
        ),
        record
    );
    std::os::unix::fs::symlink(&foreign, case.store().join("job-redirect")).unwrap();
    assert_eq!(
        case.run(&mut store_cli(
            &case,
            &case.data_home(),
            &["show", "job-redirect", "--json"]
        ))
        .0
        .code(),
        Some(1)
    );
    let redirected_data = case.root().join("redirected namespace");
    private_tree(&redirected_data.join("coven"));
    std::os::unix::fs::symlink(
        other_data.join("coven/jobs"),
        redirected_data.join("coven/jobs"),
    )
    .unwrap();
    let (status, stdout, _) =
        case.run(&mut store_cli(&case, &redirected_data, &["list", "--json"]));
    assert_eq!(status.code(), Some(1));
    assert!(stdout.is_empty());
    assert_eq!(owned_snapshot(&other_data), before_other);
    assert_eq!(fs::read(sentinel).unwrap(), b"DO NOT LOAD EXTERNAL CONTENT");
    assert!(!case.root().join("attempts").exists());
}
