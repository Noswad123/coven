//! Attempt CLI acceptance using public-CLI Ygg and agent protocol doubles only.
//! Configured attachment receipts are simulated, not private-file copies or
//! qualification of installed Ygg configuration, hooks, filters, or credentials.
#![cfg(target_os = "linux")]
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    cell::Cell,
    ffi::CString,
    fs::{self, OpenOptions},
    os::unix::{ffi::OsStrExt, fs::MetadataExt, process::CommandExt},
    path::{Path, PathBuf},
    process::{Child, Command, ExitStatus, Stdio},
    time::{Duration, Instant},
};

struct RunDir(Option<tempfile::TempDir>);
impl RunDir {
    fn new() -> Self {
        let parent =
            PathBuf::from(std::env::var_os("TMPDIR").expect("QA must supply disk-backed TMPDIR"))
                .canonicalize()
                .unwrap();
        assert!(!parent.starts_with("/tmp") && !parent.starts_with("/dev/shm"));
        let name = CString::new(parent.as_os_str().as_bytes()).unwrap();
        let mut stat = std::mem::MaybeUninit::<libc::statfs>::uninit();
        assert_eq!(unsafe { libc::statfs(name.as_ptr(), stat.as_mut_ptr()) }, 0);
        let stat = unsafe { stat.assume_init() };
        assert_ne!(stat.f_type, 0x0102_1994);
        assert_ne!(stat.f_type, 0x8584_58f6);
        assert!(
            u128::from(stat.f_bavail) * u128::try_from(stat.f_bsize).unwrap() > 64 * 1024 * 1024
        );
        Self(Some(
            tempfile::Builder::new()
                .prefix("coven-attempt-")
                .tempdir_in(parent)
                .unwrap(),
        ))
    }
    fn path(&self) -> &Path {
        self.0.as_ref().unwrap().path()
    }
}
impl Drop for RunDir {
    fn drop(&mut self) {
        if let Err(error) = self.0.take().unwrap().close() {
            if std::thread::panicking() {
                eprintln!("attempt fixture cleanup failed: {error}");
            } else {
                panic!("attempt fixture cleanup failed: {error}");
            }
        }
    }
}

struct Process {
    child: Child,
    root: PathBuf,
    out: PathBuf,
    err: PathBuf,
    status: Option<ExitStatus>,
    owner: bool,
}
impl Process {
    fn finish(&mut self, seconds: u64) -> (ExitStatus, Vec<u8>, Vec<u8>) {
        let end = Instant::now() + Duration::from_secs(seconds);
        loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                self.status = Some(status);
                return (
                    status,
                    fs::read(&self.out).unwrap(),
                    fs::read(&self.err).unwrap(),
                );
            }
            assert!(Instant::now() < end, "bounded attempt CLI/fixture deadline");
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}
impl Drop for Process {
    fn drop(&mut self) {
        if self.status.is_some() || matches!(self.child.try_wait(), Ok(Some(_))) {
            return;
        }
        if self.owner {
            let _ = fs::write(self.root.join("stop"), b"cooperative cleanup");
            unsafe {
                libc::kill(self.child.id() as i32, libc::SIGINT);
            }
        }
        let end = Instant::now() + Duration::from_secs(if self.owner { 8 } else { 0 });
        while Instant::now() < end {
            if matches!(self.child.try_wait(), Ok(Some(_))) {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        unsafe {
            libc::kill(-(self.child.id() as i32), libc::SIGKILL);
            libc::kill(self.child.id() as i32, libc::SIGKILL);
        }
        let end = Instant::now() + Duration::from_secs(1);
        while Instant::now() < end {
            if matches!(self.child.try_wait(), Ok(Some(_))) {
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        eprintln!(
            "attempt fixture could not confirm reaping PID {}",
            self.child.id()
        );
    }
}

struct Harness {
    temporary: RunDir,
    serial: Cell<u64>,
    git: PathBuf,
    base: String,
    source_index: Vec<u8>,
    source_index_mode: u32,
    source_head: Vec<u8>,
    source_files: Vec<(PathBuf, Vec<u8>, u32)>,
}
impl Harness {
    fn new(mode: &str) -> Self {
        let temporary = RunDir::new();
        let root = temporary.path();
        for name in ["bin", "source", "empty-template"] {
            fs::create_dir(root.join(name)).unwrap();
        }
        fs::write(
            root.join("fixture-owned"),
            b"only descendants belong to this run",
        )
        .unwrap();
        fs::write(root.join("mode"), mode).unwrap();
        let git = ["/usr/bin/git", "/bin/git"]
            .into_iter()
            .map(PathBuf::from)
            .find(|path| path.is_file())
            .unwrap()
            .canonicalize()
            .unwrap();
        fs::write(root.join("real-git"), git.to_str().unwrap()).unwrap();
        let mut harness = Self {
            temporary,
            serial: Cell::new(0),
            git,
            base: String::new(),
            source_index: Vec::new(),
            source_index_mode: 0,
            source_head: Vec::new(),
            source_files: Vec::new(),
        };
        let rustc = harness.rustc();
        let fixture = harness.root().join("bin/ygg");
        let mut compiler = Command::new(rustc);
        compiler
            .arg("--edition=2021")
            .arg(
                Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("tests/support/attempt_backend_fixture.rs"),
            )
            .arg("-o")
            .arg(&fixture)
            .env("RUSTUP_AUTO_INSTALL", "0");
        let (status, _, err) = harness.spawn(&mut compiler, false).finish(30);
        assert!(status.success(), "{}", String::from_utf8_lossy(&err));
        for name in ["djinn", "opencode", "nvim"] {
            fs::copy(&fixture, harness.root().join("bin").join(name)).unwrap();
        }
        std::os::unix::fs::symlink(&harness.git, harness.root().join("bin/git")).unwrap();
        harness.git(&[
            "init",
            "-q",
            &format!(
                "--template={}",
                harness.root().join("empty-template").display()
            ),
        ]);
        harness.git(&["config", "--local", "user.name", "Inert Attempt Fixture"]);
        harness.git(&[
            "config",
            "--local",
            "user.email",
            "inert-attempt@example.invalid",
        ]);
        fs::write(
            harness.source().join("tracked.txt"),
            b"committed baseline\n",
        )
        .unwrap();
        fs::write(harness.source().join("staged.txt"), b"baseline staged\n").unwrap();
        fs::write(harness.source().join(".gitignore"), b"ignored.source\n").unwrap();
        harness.git(&["add", "--", "tracked.txt", "staged.txt", ".gitignore"]);
        harness.git(&["commit", "-qm", "private committed attempt base"]);
        harness.base = String::from_utf8(harness.git(&["rev-parse", "HEAD"]))
            .unwrap()
            .strip_suffix('\n')
            .unwrap()
            .to_owned();
        fs::write(harness.root().join("base"), &harness.base).unwrap();
        let common = harness.source().join(".git").canonicalize().unwrap();
        fs::write(
            harness.root().join("repo-id"),
            format!("{:x}", Sha256::digest(common.as_os_str().as_bytes())),
        )
        .unwrap();
        fs::write(
            harness.root().join("configured-consent.json"),
            serde_json::to_vec(&simulated_consent(&harness)).unwrap(),
        )
        .unwrap();
        let meta = fs::metadata(harness.root()).unwrap();
        fs::write(
            harness.root().join("parent-identity"),
            format!("{}:{}", meta.dev(), meta.ino()),
        )
        .unwrap();
        // Dirty source remains outside the committed-base checkout contract.
        fs::write(harness.source().join("staged.txt"), b"SOURCE_STAGED_KEEP\n").unwrap();
        harness.git(&["add", "--", "staged.txt"]);
        fs::write(
            harness.source().join("staged.txt"),
            b"SOURCE_UNSTAGED_AFTER_STAGE_KEEP\n",
        )
        .unwrap();
        fs::write(
            harness.source().join("tracked.txt"),
            b"SOURCE_UNSTAGED_KEEP\n",
        )
        .unwrap();
        fs::write(
            harness.source().join("untracked.txt"),
            b"SOURCE_UNTRACKED_KEEP\n",
        )
        .unwrap();
        fs::write(
            harness.source().join("ignored.source"),
            b"SOURCE_IGNORED_KEEP\n",
        )
        .unwrap();
        harness.source_index = fs::read(common.join("index")).unwrap();
        harness.source_index_mode = fs::metadata(common.join("index")).unwrap().mode();
        harness.source_head = fs::read(common.join("HEAD")).unwrap();
        harness.source_files = source_files(&harness.source());
        fs::write(
            harness.root().join("task.txt"),
            b"Implement the bounded target change and independently review it.\n",
        )
        .unwrap();
        harness
    }
    fn root(&self) -> &Path {
        self.temporary.path()
    }
    fn source(&self) -> PathBuf {
        self.root().join("source")
    }
    fn target(&self) -> PathBuf {
        self.root().join("attempt checkout ; literal")
    }
    fn data(&self) -> PathBuf {
        self.root().join("data")
    }
    fn attempts(&self) -> PathBuf {
        self.data().join("coven/attempts")
    }
    fn jobs(&self) -> PathBuf {
        self.data().join("coven/jobs")
    }
    fn spawn(&self, command: &mut Command, owner: bool) -> Process {
        let serial = self.serial.get();
        self.serial.set(serial + 1);
        let out = self.root().join(format!("capture-{serial}.out"));
        let err = self.root().join(format!("capture-{serial}.err"));
        if command.get_program() == std::ffi::OsStr::new(env!("CARGO_BIN_EXE_coven")) {
            command
                .env("HOME", self.root().join("home"))
                .env("PATH", self.root().join("bin"));
        }
        command
            .env("XDG_DATA_HOME", self.data())
            .env("XDG_STATE_HOME", self.root().join("state"))
            .env("TMPDIR", self.root())
            .stdin(Stdio::null())
            .stdout(
                OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&out)
                    .unwrap(),
            )
            .stderr(
                OpenOptions::new()
                    .append(true)
                    .create_new(true)
                    .open(&err)
                    .unwrap(),
            )
            .process_group(0);
        Process {
            child: command.spawn().unwrap(),
            root: self.root().into(),
            out,
            err,
            status: None,
            owner,
        }
    }
    fn rustc(&self) -> PathBuf {
        let selected = PathBuf::from(std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into()));
        let compiler = if selected.components().count() == 1 {
            std::env::split_paths(&std::env::var_os("PATH").unwrap())
                .map(|base| base.join(&selected))
                .find(|path| path.is_file())
                .unwrap()
                .canonicalize()
                .unwrap()
        } else {
            selected.canonicalize().unwrap()
        };
        if compiler.file_name().unwrap() != "rustup" {
            return compiler;
        }
        let mut which = Command::new(compiler);
        which
            .args(["which", "rustc"])
            .env("RUSTUP_AUTO_INSTALL", "0");
        let (status, out, err) = self.spawn(&mut which, false).finish(10);
        assert!(
            status.success(),
            "select installed RUSTC: {}",
            String::from_utf8_lossy(&err)
        );
        let compiler = PathBuf::from(std::str::from_utf8(&out).unwrap().trim())
            .canonicalize()
            .unwrap();
        assert_ne!(compiler.file_name().unwrap(), "rustup");
        compiler
    }
    fn git(&self, args: &[&str]) -> Vec<u8> {
        assert!(self.source().starts_with(self.root()));
        let mut command = Command::new(&self.git);
        command
            .args([
                "-c",
                "core.hooksPath=/dev/null",
                "-c",
                "core.fsmonitor=false",
                "-c",
                "gc.auto=0",
                "-c",
                "maintenance.auto=false",
            ])
            .args(args)
            .current_dir(self.source())
            .env_clear()
            .env("HOME", self.root().join("home"))
            .env("PATH", self.root().join("bin"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_OPTIONAL_LOCKS", "0");
        let (status, out, err) = self.spawn(&mut command, false).finish(5);
        assert!(
            status.success(),
            "private Git {args:?}: {}",
            String::from_utf8_lossy(&err)
        );
        assert!(err.is_empty());
        out
    }
    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_coven"));
        command
            .arg("attempt")
            .args(args)
            .current_dir(self.root())
            .env_remove("COVEN_JOB_CONTEXT");
        command
    }
    fn plan_command(&self) -> Command {
        let mut command = self.command(&["plan"]);
        command
            .arg(self.source())
            .args([
                "--base",
                &self.base,
                "--branch",
                "fixture-attempt",
                "--path",
            ])
            .arg(self.target());
        command
    }
    fn plan(&self) -> Value {
        let (status, out, err) = self.spawn(&mut self.plan_command(), false).finish(15);
        assert!(status.success(), "{}", String::from_utf8_lossy(&err));
        assert!(err.is_empty());
        let plan: Value = serde_json::from_slice(&out).unwrap();
        assert_eq!(plan["contract"], "coven.attempt-plan.v1");
        assert!(!self.target().exists());
        assert!(!self.attempts().exists());
        plan
    }
    fn save_plan(&self, plan: &Value) -> PathBuf {
        let path = self.root().join("approved-input.json");
        fs::write(&path, serde_json::to_vec_pretty(plan).unwrap()).unwrap();
        path
    }
    fn run_command(&self, path: &Path, agent: &str) -> Command {
        let mut command = self.command(&["run", "--plan-file"]);
        command
            .arg(path)
            .args(["--apply-checkout", "--prompt-file"])
            .arg(self.root().join("task.txt"))
            .args([
                "--agent",
                agent,
                "--timeout-seconds",
                "20",
                "--max-output-bytes",
                "131072",
                "--json",
            ]);
        command
    }
    fn run(&self, command: &mut Command) -> (ExitStatus, Vec<u8>, Vec<u8>) {
        self.spawn(command, true).finish(35)
    }
    fn calls(&self) -> Vec<Value> {
        fs::read_to_string(self.root().join("ygg.calls.jsonl"))
            .unwrap_or_default()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }
    fn apply_calls(&self) -> usize {
        self.calls()
            .iter()
            .filter(|call| {
                call["args"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|arg| arg == "--apply")
            })
            .count()
    }
    fn source_unchanged(&self) {
        assert_eq!(source_files(&self.source()), self.source_files);
        assert_eq!(
            fs::read(self.source().join(".git/index")).unwrap(),
            self.source_index
        );
        assert_eq!(
            fs::metadata(self.source().join(".git/index"))
                .unwrap()
                .mode(),
            self.source_index_mode
        );
        assert_eq!(
            fs::read(self.source().join(".git/HEAD")).unwrap(),
            self.source_head
        );
        assert_eq!(
            String::from_utf8(self.git(&["rev-parse", "HEAD"]))
                .unwrap()
                .strip_suffix('\n')
                .unwrap(),
            self.base
        );
    }
}
fn source_files(source: &Path) -> Vec<(PathBuf, Vec<u8>, u32)> {
    let mut files = fs::read_dir(source)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.file_name().unwrap() != ".git")
        .map(|path| {
            let meta = fs::symlink_metadata(&path).unwrap();
            assert!(meta.is_file());
            (
                path.file_name().unwrap().into(),
                fs::read(&path).unwrap(),
                meta.mode(),
            )
        })
        .collect::<Vec<_>>();
    files.sort();
    files
}
fn simulated_consent(h: &Harness) -> Value {
    let common = h.source().join(".git").canonicalize().unwrap();
    let data = h.root().join("data/yggdrasil/repos");
    let common_identity = "fixture-common-identity";
    // Match Go guardDigest's byte-length framing without inspecting attachments.
    let mut scope = Sha256::new();
    for part in [
        common.to_str().unwrap(),
        common_identity,
        data.to_str().unwrap(),
    ] {
        scope.update(format!("{}:{part}", part.len()).as_bytes());
    }
    json!({
        "version": 1,
        "initialized": true,
        "scope_digest": format!("{:x}", scope.finalize()),
        "common_identity": common_identity,
        "ancestor_digest": format!("{:x}", Sha256::digest(b"simulated-fixture-ancestors")),
        "data_root_identity": "fixture-data-root-identity",
        "store_identity": "fixture-store-identity",
        "private_identity": "fixture-private-identity",
        "files_identity": "fixture-files-identity",
        "git_identity": "fixture-git-identity",
        "config_identity": "fixture-config-identity",
        "config_digest": format!("{:x}", Sha256::digest(b"simulated-fixture-mapping")),
        "mapping_count": 1
    })
}

fn object_at(path: &Path) -> Value {
    serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
}

fn go_ordered_create_plan_bytes(plan: &Value) -> Vec<u8> {
    // Independent fixture producer order: contract.go Plan/CreateParams and
    // public_workflow.go publicPlanEvidence. These previews use the create-only
    // variant; the full semantic equality below rejects any unmodeled fields.
    #[derive(serde::Serialize)]
    struct Create<'a> {
        branch_mode: &'a str,
        branch: &'a str,
        base: &'a str,
        path: &'a str,
    }
    #[derive(serde::Serialize)]
    struct Evidence<'a> {
        version: u64,
        internal_digest: &'a str,
        create: Create<'a>,
    }
    #[derive(serde::Serialize)]
    struct Plan<'a> {
        version: u64,
        action: &'a str,
        operation_id: &'a str,
        original_intent_digest: &'a str,
        repo_id: &'a str,
        source_dir: &'a str,
        inventory_revision: &'a str,
        path: &'a str,
        branch_mode: &'a str,
        branch: &'a str,
        base_commit: &'a str,
        parent_path: &'a str,
        parent_identity: &'a str,
        warnings: &'a Value,
        digest: &'a str,
        evidence: Evidence<'a>,
    }
    let evidence = &plan["evidence"];
    let create = &evidence["create"];
    let encoded = serde_json::to_string(&Plan {
        version: plan["version"].as_u64().unwrap(),
        action: plan["action"].as_str().unwrap(),
        operation_id: plan["operation_id"].as_str().unwrap(),
        original_intent_digest: plan["original_intent_digest"].as_str().unwrap(),
        repo_id: plan["repo_id"].as_str().unwrap(),
        source_dir: plan["source_dir"].as_str().unwrap(),
        inventory_revision: plan["inventory_revision"].as_str().unwrap(),
        path: plan["path"].as_str().unwrap(),
        branch_mode: plan["branch_mode"].as_str().unwrap(),
        branch: plan["branch"].as_str().unwrap(),
        base_commit: plan["base_commit"].as_str().unwrap(),
        parent_path: plan["parent_path"].as_str().unwrap(),
        parent_identity: plan["parent_identity"].as_str().unwrap(),
        warnings: &plan["warnings"],
        digest: plan["digest"].as_str().unwrap(),
        evidence: Evidence {
            version: evidence["version"].as_u64().unwrap(),
            internal_digest: evidence["internal_digest"].as_str().unwrap(),
            create: Create {
                branch_mode: create["branch_mode"].as_str().unwrap(),
                branch: create["branch"].as_str().unwrap(),
                base: create["base"].as_str().unwrap(),
                path: create["path"].as_str().unwrap(),
            },
        },
    })
    .unwrap();
    // Go's encoding/json escapes HTML and the two JavaScript line separators.
    let bytes = encoded
        .replace('&', "\\u0026")
        .replace('<', "\\u003c")
        .replace('>', "\\u003e")
        .replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029")
        .into_bytes();
    assert!(bytes.starts_with(b"{\"version\":1,\"action\":\"create\","));
    assert_eq!(serde_json::from_slice::<Value>(&bytes).unwrap(), *plan);
    bytes
}
fn attempt_dir(h: &Harness, plan: &Value) -> PathBuf {
    h.attempts().join(format!(
        "attempt-{}",
        plan["operation_id"].as_str().unwrap()
    ))
}
fn assert_no_workflow(h: &Harness) {
    assert!(!h.root().join("implementer.ready").exists());
    assert!(!h.jobs().exists());
}
fn wait_ready(h: &Harness, owner: &mut Process, marker: &str) {
    let end = Instant::now() + Duration::from_secs(10);
    while !h.root().join(marker).exists() {
        assert!(
            owner.child.try_wait().unwrap().is_none(),
            "owner exited: {}",
            fs::read_to_string(&owner.err).unwrap()
        );
        assert!(Instant::now() < end);
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn outcome_record(
    h: &Harness,
    plan: &Value,
    result: (ExitStatus, Vec<u8>, Vec<u8>),
    code: i32,
) -> Value {
    let (status, stdout, stderr) = result;
    assert_eq!(
        status.code(),
        Some(code),
        "{}",
        String::from_utf8_lossy(&stderr)
    );
    let directory = attempt_dir(h, plan);
    let record = object_at(&directory.join("result.json"));
    assert_eq!(record["contract"], "coven.attempt.v1");
    assert_eq!(record["schema_version"], 1);
    let initial = object_at(&directory.join("running.json"));
    assert_eq!(initial["control"], record["control"]);
    assert_eq!(initial["task"], record["task"]);
    assert_eq!(record["operation_id"], plan["operation_id"]);
    assert_eq!(record["source_directory"], h.source().to_str().unwrap());
    assert_eq!(record["target_directory"], h.target().to_str().unwrap());
    assert_eq!(record["cleanup"]["all_started_children_reaped"], true);
    assert_eq!(record["cleanup"]["remote_cancellation_confirmed"], false);
    assert_eq!(record["cleanup"]["backend_quiescence"], "unknown");
    for entry in fs::read_dir(&directory).unwrap() {
        let path = entry.unwrap().path();
        if path.is_file() {
            assert_eq!(fs::metadata(&path).unwrap().mode() & 0o777, 0o600);
            let name = path.file_name().unwrap().to_str().unwrap();
            if name.ends_with(".stdout.json") {
                assert!(fs::metadata(&path).unwrap().len() <= 1024 * 1024);
            }
            if name.ends_with(".stderr.log") {
                assert!(fs::metadata(&path).unwrap().len() <= 64 * 1024);
            }
        }
    }
    if !stdout.is_empty() {
        assert_eq!(serde_json::from_slice::<Value>(&stdout).unwrap(), record);
    } else {
        assert!(!stderr.is_empty());
    }
    assert_eq!(record["task_verification"], "not_performed");
    record
}
fn cli_json(h: &Harness, args: &[&str], code: i32) -> Value {
    let (status, out, err) = h.spawn(&mut h.command(args), false).finish(5);
    assert_eq!(
        status.code(),
        Some(code),
        "{}",
        String::from_utf8_lossy(&err)
    );
    assert!(err.is_empty());
    serde_json::from_slice(&out).unwrap()
}
fn attempt_id(plan: &Value) -> String {
    format!("attempt-{}", plan["operation_id"].as_str().unwrap())
}
fn job_record(h: &Harness, record: &Value) -> Value {
    object_at(
        &h.jobs()
            .join(record["workflow_job"]["job_id"].as_str().unwrap())
            .join("result.json"),
    )
}
fn no_owner_nodes(h: &Harness) {
    for store in [h.attempts(), h.jobs()] {
        if let Ok(entries) = fs::read_dir(store) {
            for entry in entries {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    assert!(!path.join("control.sock").exists());
                }
            }
        }
    }
    for name in ["implementer", "reviewer"] {
        let path = h.root().join(format!("{name}.job"));
        if path.is_file() {
            let job = PathBuf::from(fs::read_to_string(path).unwrap());
            for file in ["fixture.pid", "owned-cli.pid"] {
                let pid: u32 = fs::read_to_string(job.join(file)).unwrap().parse().unwrap();
                assert!(!Path::new("/proc").join(pid.to_string()).exists());
            }
        }
    }
    let apply = h.root().join("apply.pid");
    if apply.is_file() {
        let pid: u32 = fs::read_to_string(apply).unwrap().parse().unwrap();
        assert!(!Path::new("/proc").join(pid.to_string()).exists());
    }
}

#[test]
fn plan_is_public_cli_json_only_with_configured_attachment_disclosure_and_no_product_writes() {
    let h = Harness::new("configured");
    let plan = h.plan();
    assert_eq!(plan["version"], 1);
    assert_eq!(plan["source_directory"], h.source().to_str().unwrap());
    assert_eq!(plan["target_directory"], h.target().to_str().unwrap());
    assert_eq!(plan["base_commit"], h.base);
    assert_eq!(plan["branch"], "fixture-attempt");
    assert_eq!(plan["workflow"], "implement-review");
    assert_eq!(plan["source_policy"], "committed_base_only");
    assert_eq!(plan["attachment_policy"], "ygg_configured_at_apply");
    let warnings = plan["warnings"].to_string().to_lowercase();
    assert!(
        warnings.contains("attach")
            && warnings.contains("private")
            && warnings.contains("hook")
            && warnings.contains("filter")
            && warnings.contains("sandbox")
    );
    let public = &plan["ygg_preview"];
    assert_eq!(public["contract"], "ygg.worktree.v1");
    assert_eq!(public["request_id"], "cli");
    assert_eq!(public["disposition"], "preview");
    assert_eq!(plan["operation_id"], public["operation_id"]);
    assert_eq!(public["attempt_id"], Value::Null);
    let expected_saved_bytes = go_ordered_create_plan_bytes(&public["plan"]);
    assert_ne!(
        expected_saved_bytes,
        serde_json::to_vec(&public["plan"]).unwrap(),
        "the golden must catch sorted-key reserialization"
    );
    assert_eq!(
        plan["ygg_plan_sha256"],
        format!("{:x}", Sha256::digest(&expected_saved_bytes))
    );
    assert!(serde_json::to_vec_pretty(&plan).unwrap().len() <= 128 * 1024);
    assert_eq!(h.apply_calls(), 0);
    assert!(!h.data().join("coven").exists());
    h.source_unchanged();
}

#[test]
fn apply_ack_is_required_even_for_dry_run_and_preview_run_never_provisions() {
    let h = Harness::new("configured");
    let plan = h.plan();
    let file = h.save_plan(&plan);
    for dry in [false, true] {
        let mut command = h.command(&["run", "--plan-file"]);
        command
            .arg(&file)
            .arg("--prompt-file")
            .arg(h.root().join("task.txt"))
            .arg("--json");
        if dry {
            command.arg("--dry-run");
        }
        let (status, out, err) = h.spawn(&mut command, false).finish(5);
        assert_eq!(status.code(), Some(2));
        assert!(out.is_empty() && !err.is_empty());
    }
    let mut command = h.run_command(&file, "djinn");
    command.arg("--dry-run");
    let (status, out, err) = h.run(&mut command);
    assert!(status.success() && err.is_empty());
    let preview: Value = serde_json::from_slice(&out).unwrap();
    assert!(preview.is_object());
    assert_eq!(h.apply_calls(), 0);
    assert!(!h.target().exists() && !h.attempts().exists() && !h.jobs().exists());
    h.source_unchanged();
}

#[test]
fn attempt_parser_accepts_one_new_task_only_and_refuses_intent_or_workflow_overrides() {
    let h = Harness::new("configured");
    let plan = h.plan();
    let file = h.save_plan(&plan);
    let file = file.to_str().unwrap();
    for extra in [
        vec![],
        vec!["--prompt", "--dry-run"],
        vec!["--prompt", "one", "--prompt", "two"],
        vec!["--prompt", "one", "--prompt-file", "irrelevant"],
        vec!["--from", "job-not-a-new-task"],
        vec!["--prompt", "one", "--workers", "1"],
        vec!["--prompt", "one", "--workflow", "implement-review"],
        vec!["--prompt", "one", "--branch", "override"],
        vec!["--prompt", "one", "--base", "HEAD"],
        vec!["--prompt", "one", "--path", "/not-selected"],
    ] {
        let mut command = h.command(&["run", "--plan-file", file, "--apply-checkout", "--json"]);
        command.args(extra);
        let (status, out, err) = h.spawn(&mut command, false).finish(5);
        assert_eq!(status.code(), Some(2));
        assert!(out.is_empty() && !err.is_empty());
    }
    assert_eq!(h.apply_calls(), 0);
    assert!(!h.attempts().exists());
    h.source_unchanged();
}

#[test]
fn capability_and_public_preview_mismatch_or_overflow_are_refused_without_allocation() {
    for mode in [
        "capabilities-missing",
        "capabilities-overflow",
        "preview-bad-operation",
        "preview-malformed",
    ] {
        let h = Harness::new(mode);
        let (status, out, err) = h.spawn(&mut h.plan_command(), false).finish(15);
        assert!(!status.success(), "{mode}");
        assert!(out.is_empty() && !err.is_empty());
        assert_eq!(h.apply_calls(), 0);
        assert!(!h.target().exists() && !h.attempts().exists() && !h.jobs().exists());
        h.source_unchanged();
    }
}

#[test]
fn saved_plan_binding_and_framing_tampering_never_reaches_apply() {
    let h = Harness::new("configured");
    let original = h.plan();
    for key in [
        "operation_id",
        "source_directory",
        "target_directory",
        "base_commit",
        "branch",
        "workflow",
        "source_policy",
        "attachment_policy",
        "ygg_plan_sha256",
    ] {
        let mut plan = original.clone();
        plan[key] = json!("tampered-value");
        let file = h.save_plan(&plan);
        let (status, _, err) = h.run(&mut h.run_command(&file, "djinn"));
        assert_eq!(status.code(), Some(1), "{key}");
        assert!(!err.is_empty());
        assert_eq!(h.apply_calls(), 0);
        assert!(!h.attempts().exists());
    }
    let file = h.save_plan(&original);
    for bytes in [b"{malformed".to_vec(), vec![b' '; 128 * 1024 + 1]] {
        fs::write(&file, bytes).unwrap();
        assert_eq!(h.run(&mut h.run_command(&file, "djinn")).0.code(), Some(1));
        assert_eq!(h.apply_calls(), 0);
        assert!(!h.attempts().exists());
    }
    let file = h.save_plan(&original);
    fs::create_dir(h.target()).unwrap();
    assert_eq!(h.run(&mut h.run_command(&file, "djinn")).0.code(), Some(1));
    assert_eq!(h.apply_calls(), 0);
    assert!(!h.attempts().exists());
    h.source_unchanged();
}

#[test]
fn apply_once_creates_a_fresh_clean_committed_base_then_runs_two_inert_roles_for_both_agents() {
    for (agent, mode) in [
        ("djinn", "configured"),
        ("opencode", "configured"),
        ("djinn", "unconfigured"),
    ] {
        let h = Harness::new(mode);
        let plan = h.plan();
        let file = h.save_plan(&plan);
        let record = outcome_record(&h, &plan, h.run(&mut h.run_command(&file, agent)), 0);
        assert_eq!(record["status"], "completed");
        assert_eq!(record["provisioning"]["outcome"], "succeeded");
        assert_eq!(record["workflow_job"]["eligible"], true);
        assert_eq!(h.apply_calls(), 1);
        let root = job_record(&h, &record);
        assert_eq!(root["workflow"]["kind"], "implement_review_v1");
        assert_eq!(root["status"], "managed_completed");
        assert_eq!(root["workspace"], h.target().to_str().unwrap());
        assert_eq!(root["lineage"]["association"], "root");
        assert_eq!(root["lineage"]["parent_job_id"], Value::Null);
        assert_eq!(root["workflow"]["roles"].as_array().unwrap().len(), 2);
        let report = fs::read(attempt_dir(&h, &plan).join("answer.txt")).unwrap();
        assert!(
            std::str::from_utf8(&report)
                .unwrap()
                .contains("HIGH: inert finding")
        );
        assert_eq!(
            report,
            fs::read(
                h.jobs()
                    .join(record["workflow_job"]["job_id"].as_str().unwrap())
                    .join("answer.txt")
            )
            .unwrap()
        );
        assert_eq!(
            fs::read(h.target().join("staged.txt")).unwrap(),
            b"baseline staged\n"
        );
        // These markers are not attachment targets in this simulated policy.
        // Normal configured attachments are approved, not prohibited by this test.
        assert!(
            !h.target().join("untracked.txt").exists()
                && !h.target().join("ignored.source").exists()
        );
        assert!(h.target().join(".git").is_file());
        h.source_unchanged();
        no_owner_nodes(&h);
    }
}

#[test]
fn retained_apply_receipt_uses_internal_plan_digest_without_public_evidence() {
    let h = Harness::new("configured");
    let plan = h.plan();
    let file = h.save_plan(&plan);
    let record = outcome_record(&h, &plan, h.run(&mut h.run_command(&file, "djinn")), 0);
    assert_eq!(record["status"], "completed");
    let saved_bytes = fs::read(attempt_dir(&h, &plan).join("ygg.plan.json")).unwrap();
    assert_eq!(
        saved_bytes,
        go_ordered_create_plan_bytes(&plan["ygg_preview"]["plan"])
    );
    assert_eq!(
        serde_json::from_slice::<Value>(&saved_bytes).unwrap(),
        plan["ygg_preview"]["plan"]
    );
    assert_eq!(
        plan["ygg_plan_sha256"],
        format!("{:x}", Sha256::digest(&saved_bytes))
    );
    let apply = object_at(&h.root().join("apply.response.json"));
    let receipt = &apply["receipt"];
    assert_eq!(receipt, &object_at(&h.root().join("baseline.receipt.json")));
    assert_eq!(
        receipt["namespace_id"],
        "11111111-1111-4111-8111-111111111111"
    );
    assert_eq!(
        receipt["intent"],
        json!({
            "action": "create",
            "source_dir": h.source(),
            "params": plan["ygg_preview"]["plan"]["evidence"]["create"],
            "data_root": h.root().join("data/yggdrasil/repos"),
            "state_root": h.root().join("state/yggdrasil/worktrees")
        })
    );
    assert_eq!(receipt["attachment_consent"], simulated_consent(&h));
    assert_eq!(receipt["attachment_consent"].as_object().unwrap().len(), 13);
    assert_eq!(receipt["status"], "complete");
    assert!(receipt.get("pending_phase").is_none());
    assert_eq!(
        receipt["worker_epoch"],
        "33333333-3333-4333-8333-333333333333"
    );
    assert!(receipt.get("hosted_open_evidence").is_none());
    assert!(receipt["plan"].get("evidence").is_none());
    assert_eq!(
        receipt["plan"]["digest"],
        plan["ygg_preview"]["plan"]["evidence"]["internal_digest"]
    );
    assert_ne!(
        receipt["plan"]["digest"],
        plan["ygg_preview"]["plan"]["digest"]
    );
    assert_eq!(receipt["phases"]["attachment"]["state"], "succeeded");
    assert_eq!(
        receipt["attachment_effects"],
        json!({"changed":true,"links_created":1,"release_healthy":true})
    );
    assert_eq!(
        attempt_id(&plan).strip_prefix("attempt-").unwrap(),
        plan["operation_id"].as_str().unwrap()
    );
    assert_ne!(plan["operation_id"], apply["receipt"]["checkout_id"]);
    assert_eq!(apply["attempt_id"], Value::Null);
    h.source_unchanged();
    no_owner_nodes(&h);
}

#[test]
fn an_existing_attempt_is_not_a_resume_and_historical_apply_receipts_never_dispatch() {
    let h = Harness::new("configured");
    let plan = h.plan();
    let file = h.save_plan(&plan);
    outcome_record(&h, &plan, h.run(&mut h.run_command(&file, "djinn")), 0);
    let before = fs::read(attempt_dir(&h, &plan).join("result.json")).unwrap();
    let calls = h.apply_calls();
    assert_eq!(h.run(&mut h.run_command(&file, "djinn")).0.code(), Some(1));
    assert_eq!(h.apply_calls(), calls);
    assert_eq!(
        fs::read(attempt_dir(&h, &plan).join("result.json")).unwrap(),
        before
    );
    h.source_unchanged();
    let h = Harness::new("historical");
    let plan = h.plan();
    let file = h.save_plan(&plan);
    let record = outcome_record(&h, &plan, h.run(&mut h.run_command(&file, "djinn")), 1);
    assert_ne!(record["provisioning"]["outcome"], "succeeded");
    assert_no_workflow(&h);
    assert_eq!(h.apply_calls(), 1);
    assert!(h.target().is_dir());
    no_owner_nodes(&h);
}

#[test]
fn refusal_incomplete_attachments_and_uncertain_evidence_never_launch_or_remove_checkout() {
    for mode in [
        "refused",
        "attachment-failed",
        "uncertain",
        "receipt-complete-pending-phase",
        "receipt-missing-worker-epoch",
        "receipt-invalid-worker-epoch",
        "receipt-hosted-open-evidence",
    ] {
        let h = Harness::new(mode);
        let plan = h.plan();
        let file = h.save_plan(&plan);
        let record = outcome_record(&h, &plan, h.run(&mut h.run_command(&file, "djinn")), 1);
        assert_ne!(record["status"], "completed");
        assert_ne!(record["provisioning"]["outcome"], "succeeded");
        assert_no_workflow(&h);
        assert!(
            !h.calls().iter().any(|call| call["args"]
                .as_array()
                .unwrap()
                .iter()
                .any(|arg| arg == "open")),
            "invalid receipt must not authorize even checkout open"
        );
        assert_eq!(h.apply_calls(), 1);
        if mode != "refused" {
            assert!(h.target().join(".git").is_file());
            assert_eq!(record["provisioning"]["outcome"], "unknown");
            if mode.starts_with("receipt-") {
                let apply = object_at(&h.root().join("apply.response.json"));
                assert_eq!(apply["disposition"], "succeeded");
                assert_eq!(apply["receipt"]["status"], "complete");
                match mode {
                    "receipt-complete-pending-phase" => {
                        assert_eq!(apply["receipt"]["pending_phase"], "attachment")
                    }
                    "receipt-missing-worker-epoch" => {
                        assert!(apply["receipt"].get("worker_epoch").is_none())
                    }
                    "receipt-invalid-worker-epoch" => assert_eq!(
                        apply["receipt"]["worker_epoch"],
                        "not-a-canonical-worker-uuid"
                    ),
                    "receipt-hosted-open-evidence" => {
                        assert!(apply["receipt"]["hosted_open_evidence"].is_object())
                    }
                    _ => unreachable!(),
                }
                let mut baseline = object_at(&h.root().join("baseline.receipt.json"));
                assert_eq!(baseline["attachment_consent"], simulated_consent(&h));
                match mode {
                    "receipt-complete-pending-phase" => {
                        baseline["pending_phase"] = json!("attachment")
                    }
                    "receipt-missing-worker-epoch" => {
                        baseline.as_object_mut().unwrap().remove("worker_epoch");
                    }
                    "receipt-invalid-worker-epoch" => {
                        baseline["worker_epoch"] = json!("not-a-canonical-worker-uuid")
                    }
                    "receipt-hosted-open-evidence" => {
                        baseline["hosted_open_evidence"] = json!({"version": 1})
                    }
                    _ => unreachable!(),
                }
                assert_eq!(
                    apply["receipt"], baseline,
                    "only the selected field may differ"
                );
            }
        }
        h.source_unchanged();
        no_owner_nodes(&h);
    }
}

#[test]
fn malformed_or_overflowing_apply_output_retains_unknown_effect_intent_without_retry() {
    for mode in ["apply-malformed", "apply-overflow"] {
        let h = Harness::new(mode);
        let plan = h.plan();
        let file = h.save_plan(&plan);
        let record = outcome_record(&h, &plan, h.run(&mut h.run_command(&file, "djinn")), 1);
        assert_eq!(record["provisioning"]["outcome"], "unknown");
        assert_no_workflow(&h);
        assert_eq!(h.apply_calls(), 1);
        assert!(h.target().is_dir());
        let directory = attempt_dir(&h, &plan);
        assert_eq!(
            object_at(&directory.join("apply.intent.json"))["may_have_started"],
            true
        );
        assert_eq!(h.run(&mut h.run_command(&file, "djinn")).0.code(), Some(1));
        assert_eq!(h.apply_calls(), 1);
        h.source_unchanged();
        no_owner_nodes(&h);
    }
}

#[test]
fn open_identity_mismatch_or_unclean_target_refuses_workflow_without_repair() {
    for mode in [
        "open-wrong-path",
        "open-wrong-id",
        "open-wrong-branch",
        "open-wrong-head",
        "open-wrong-repo",
        "dirty-target",
        "target-pointer-source",
    ] {
        let h = Harness::new(mode);
        let plan = h.plan();
        let file = h.save_plan(&plan);
        let record = outcome_record(&h, &plan, h.run(&mut h.run_command(&file, "djinn")), 1);
        assert_ne!(record["status"], "completed");
        assert_no_workflow(&h);
        assert_eq!(h.apply_calls(), 1);
        assert!(h.target().join(".git").is_file());
        if mode == "dirty-target" {
            assert_eq!(
                fs::read(h.target().join("unexpected-untracked")).unwrap(),
                b"unclean after apply"
            );
        }
        h.source_unchanged();
        no_owner_nodes(&h);
    }
}

#[test]
fn active_attempt_cancel_is_a_receipt_not_apply_termination_or_published_success() {
    for mode in ["apply-hang", "apply-hang-after-create"] {
        let h = Harness::new(mode);
        let plan = h.plan();
        let file = h.save_plan(&plan);
        let mut owner = h.spawn(&mut h.run_command(&file, "djinn"), true);
        wait_ready(&h, &mut owner, "apply.ready");
        let id = attempt_id(&plan);
        let initial = object_at(&attempt_dir(&h, &plan).join("running.json"));
        assert_eq!(initial["control"]["contract"], "coven.attempt-control.v1");
        assert_eq!(initial["control"]["attempt_id"], id);
        let status = cli_json(&h, &["status", &id, "--json"], 0);
        assert_eq!(status["owner_state"], "confirmed");
        let accepted = cli_json(&h, &["cancel", &id, "--json"], 0);
        assert_eq!(accepted["outcome"], "requested");
        assert_eq!(accepted["termination_confirmed"], false);
        let record = outcome_record(&h, &plan, owner.finish(15), 1);
        assert_eq!(record["status"], "cancelled");
        assert_eq!(record["provisioning"]["outcome"], "unknown");
        assert_eq!(record["control"], initial["control"]);
        assert_no_workflow(&h);
        assert_eq!(h.apply_calls(), 1);
        if mode.ends_with("after-create") {
            assert!(h.target().is_dir());
        }
        h.source_unchanged();
        no_owner_nodes(&h);
    }
}

#[test]
fn one_original_attempt_deadline_bounds_stalled_apply_and_preserves_effect_uncertainty() {
    let h = Harness::new("apply-hang-after-create");
    let plan = h.plan();
    let file = h.save_plan(&plan);
    let mut command = h.command(&["run", "--plan-file"]);
    command
        .arg(&file)
        .arg("--apply-checkout")
        .arg("--prompt-file")
        .arg(h.root().join("task.txt"))
        .args([
            "--timeout-seconds",
            "3",
            "--max-output-bytes",
            "131072",
            "--json",
        ]);
    let started = Instant::now();
    let record = outcome_record(&h, &plan, h.run(&mut command), 1);
    assert!(started.elapsed() < Duration::from_secs(15));
    assert_eq!(record["status"], "timed_out");
    assert_eq!(record["provisioning"]["outcome"], "unknown");
    assert!(h.target().is_dir());
    assert_no_workflow(&h);
    assert_eq!(h.apply_calls(), 1);
    h.source_unchanged();
    no_owner_nodes(&h);
}

#[test]
fn workflow_failure_is_partial_and_does_not_turn_findings_into_acceptance_or_cross_workspace_parentage()
 {
    let h = Harness::new("workflow-fail");
    let plan = h.plan();
    let file = h.save_plan(&plan);
    let inherited = json!({"version":1,"workspace":h.source(),"job_id":"job-source-parent","root_job_id":"job-source-parent","depth":0});
    let mut command = h.run_command(&file, "opencode");
    command.env("COVEN_JOB_CONTEXT", inherited.to_string());
    let record = outcome_record(&h, &plan, h.run(&mut command), 1);
    assert_eq!(record["status"], "partial");
    assert_eq!(record["provisioning"]["outcome"], "succeeded");
    let workflow = job_record(&h, &record);
    assert_eq!(workflow["status"], "managed_partial");
    assert_eq!(workflow["lineage"]["association"], "root");
    assert_eq!(workflow["lineage"]["parent_job_id"], Value::Null);
    assert!(!h.root().join("reviewer.ready").exists());
    assert!(h.target().join("new.txt").is_file());
    h.source_unchanged();
    no_owner_nodes(&h);
}

#[test]
fn retained_attempt_show_status_cancel_and_mock_editor_use_only_selected_attempt_location() {
    let h = Harness::new("configured");
    let plan = h.plan();
    let file = h.save_plan(&plan);
    let record = outcome_record(&h, &plan, h.run(&mut h.run_command(&file, "djinn")), 0);
    let id = attempt_id(&plan);
    let directory = attempt_dir(&h, &plan);
    let raw = fs::read(directory.join("result.json")).unwrap();
    assert_eq!(cli_json(&h, &["show", &id, "--json"], 0), record);
    assert_eq!(
        cli_json(&h, &["status", &id, "--json"], 0)["recorded_status"],
        "completed"
    );
    let terminal = cli_json(&h, &["cancel", &id, "--json"], 0);
    assert_eq!(terminal["outcome"], "already_recorded_terminal");
    assert_eq!(terminal["cancel_requested"], false);
    let (status, out, err) = h.spawn(&mut h.command(&["open", &id]), false).finish(5);
    assert!(status.success() && out.is_empty() && err.is_empty());
    let editor = object_at(&h.root().join("editor.json"));
    assert_eq!(editor["args"], json!(["--", directory]));
    assert_eq!(editor["cwd"], directory.to_str().unwrap());
    assert_eq!(fs::read(directory.join("result.json")).unwrap(), raw);
    assert_eq!(h.apply_calls(), 1);
    h.source_unchanged();
    no_owner_nodes(&h);
    // Model a retained pre-terminal slot after the actual owner has closed.
    // The apply intent remains evidence of possible effects, not resume authority.
    let preparing = fs::read(directory.join("running.json")).unwrap();
    fs::write(directory.join("result.json"), &preparing).unwrap();
    let stale = cli_json(&h, &["status", &id, "--json"], 1);
    assert_eq!(stale["owner_state"], "unconfirmed");
    assert_eq!(stale["effective_status"], "interrupted_or_unknown");
    let receipt = cli_json(&h, &["cancel", &id, "--json"], 1);
    assert_eq!(receipt["outcome"], "owner_unconfirmed");
    assert_eq!(receipt["cancel_requested"], false);
    assert_eq!(fs::read(directory.join("result.json")).unwrap(), preparing);
    assert_eq!(h.apply_calls(), 1);
}

#[test]
fn task_budget_refuses_apply_before_model_cost_without_echoing_inline_content() {
    let h = Harness::new("configured");
    let plan = h.plan();
    let file = h.save_plan(&plan);
    let text = format!(
        "ATTEMPT_PRIVATE_TASK{}",
        "x".repeat(8193 - "ATTEMPT_PRIVATE_TASK".len())
    );
    let mut command = h.command(&["run", "--plan-file"]);
    command
        .arg(&file)
        .args(["--apply-checkout", "--prompt"])
        .arg(text)
        .arg("--json");
    let (status, out, err) = h.run(&mut command);
    assert_eq!(status.code(), Some(1));
    assert!(out.is_empty());
    assert!(!String::from_utf8_lossy(&err).contains("ATTEMPT_PRIVATE_TASK"));
    assert_eq!(h.apply_calls(), 0);
    assert!(!h.target().exists());
    assert_no_workflow(&h);
    h.source_unchanged();
}

#[test]
fn inline_task_and_saved_context_are_captured_once_without_source_ancestry_or_authority() {
    let h = Harness::new("source-leaf");
    let mut source = Command::new(env!("CARGO_BIN_EXE_coven"));
    source
        .args(["job", "run"])
        .arg(h.source())
        .arg("--prompt-file")
        .arg(h.root().join("task.txt"))
        .args(["--agent", "opencode", "--json"])
        .env_remove("COVEN_JOB_CONTEXT");
    let (status, out, err) = h.spawn(&mut source, true).finish(10);
    assert!(status.success() && err.is_empty());
    let original: Value = serde_json::from_slice(&out).unwrap();
    let source_dir = PathBuf::from(fs::read_to_string(h.root().join("source-job.path")).unwrap());
    assert_eq!(original, object_at(&source_dir.join("result.json")));
    assert!(!source_dir.join("control.sock").exists());
    let original_record = fs::read(source_dir.join("result.json")).unwrap();
    let original_answer = fs::read(source_dir.join("answer.txt")).unwrap();
    fs::write(h.root().join("mode"), b"configured").unwrap();
    let plan = h.plan();
    let file = h.save_plan(&plan);
    let source_id = source_dir.file_name().unwrap().to_str().unwrap();
    let large = "t".repeat(8192);
    let mut refused = h.command(&["run", "--plan-file"]);
    refused
        .arg(&file)
        .args(["--apply-checkout", "--from", source_id, "--prompt"])
        .arg(large)
        .arg("--json");
    assert_eq!(h.run(&mut refused).0.code(), Some(1));
    assert_eq!(h.apply_calls(), 0);
    assert!(!h.target().exists());
    let literal = "INLINE_ATTEMPT_NEW_TASK\n\u{e9} $(literal-only)";
    let mut command = h.command(&["run", "--plan-file"]);
    command
        .arg(&file)
        .args(["--apply-checkout", "--from", source_id, "--prompt"])
        .arg(literal)
        .args([
            "--agent",
            "djinn",
            "--timeout-seconds",
            "20",
            "--max-output-bytes",
            "131072",
            "--json",
        ]);
    let record = outcome_record(&h, &plan, h.run(&mut command), 0);
    let directory = attempt_dir(&h, &plan);
    assert_eq!(
        fs::read(directory.join("task.txt")).unwrap(),
        literal.as_bytes()
    );
    assert_eq!(
        fs::read(directory.join("context.answer.txt")).unwrap(),
        original_answer
    );
    let effective = fs::read(directory.join("prompt.txt")).unwrap();
    assert!(
        effective.ends_with(literal.as_bytes())
            && std::str::from_utf8(&effective)
                .unwrap()
                .contains("SAVED_ATTEMPT_CONTEXT")
    );
    let input = &record["input_context"];
    assert_eq!(input["source_job_id"], source_id);
    assert_eq!(input["relation"], "context_input_not_execution_parent");
    assert_eq!(
        input["source_answer_sha256"],
        format!("{:x}", Sha256::digest(&original_answer))
    );
    assert_eq!(
        input["new_task_sha256"],
        format!("{:x}", Sha256::digest(literal.as_bytes()))
    );
    assert_eq!(
        input["effective_prompt_sha256"],
        format!("{:x}", Sha256::digest(&effective))
    );
    let workflow = job_record(&h, &record);
    assert_eq!(workflow["lineage"]["association"], "root");
    assert_eq!(workflow["lineage"]["parent_job_id"], Value::Null);
    assert_eq!(
        fs::read(source_dir.join("result.json")).unwrap(),
        original_record
    );
    assert_eq!(
        fs::read(source_dir.join("answer.txt")).unwrap(),
        original_answer
    );
    h.source_unchanged();
    no_owner_nodes(&h);
}

#[test]
fn human_attempt_prepared_progress_precedes_apply_and_operator_does_not_replace_owner_captures() {
    let h = Harness::new("apply-hang");
    let plan = h.plan();
    let file = h.save_plan(&plan);
    let mut command = h.command(&["run", "--plan-file"]);
    command
        .arg(&file)
        .arg("--apply-checkout")
        .arg("--prompt-file")
        .arg(h.root().join("task.txt"))
        .args(["--timeout-seconds", "20", "--max-output-bytes", "131072"]);
    let mut owner = h.spawn(&mut command, true);
    wait_ready(&h, &mut owner, "apply.ready");
    let before = fs::read_to_string(&owner.err).unwrap();
    assert!(before.contains("Prepared"));
    assert!(!before.contains("Implement the bounded target change"));
    assert!(!before.contains('\r') && !before.contains('\x1b'));
    assert!(fs::read(&owner.out).unwrap().is_empty());
    let id = attempt_id(&plan);
    let receipt = cli_json(&h, &["cancel", &id, "--json"], 0);
    assert_eq!(receipt["outcome"], "requested");
    assert_eq!(receipt["termination_confirmed"], false);
    assert!(fs::read_to_string(&owner.err).unwrap().starts_with(&before));
    let (status, out, _) = owner.finish(15);
    assert_eq!(status.code(), Some(1));
    let human = String::from_utf8(out).unwrap();
    assert!(human.contains("Attempt record") && human.contains("Task verification: not performed"));
    assert!(!human.contains("\"schema_version\""));
    assert_no_workflow(&h);
    h.source_unchanged();
    no_owner_nodes(&h);
}
