//! ARC0090 CLI acceptance. Owned synthetic history and inert local workers only.
//! No installed providers, Ygg, Git, architecture documents, or real history.
//! QA supplies disk-backed TMPDIR under agent-test-runs; the inert worker case
//! need an absolute installed RUSTC (not a rustup proxy). No compiler download.
#![cfg(target_os = "linux")]

use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    cell::Cell,
    collections::BTreeMap,
    ffi::{CString, OsString},
    fs::{self, File, OpenOptions},
    os::{
        fd::AsRawFd,
        unix::{
            ffi::OsStrExt,
            fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt, symlink},
            net::UnixListener,
            process::CommandExt,
        },
    },
    path::{Path, PathBuf},
    process::{Child, Command, ExitStatus, Stdio},
    time::{Duration, Instant},
};

const ID: &str = "job-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const CHILD: &str = "job-bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const OTHER: &str = "job-cccccccccccccccccccccccccccccccc";
const ATTEMPT: &str = "attempt-11111111-1111-4111-8111-111111111111";
const SECRET: &[u8] = b"REMOVAL_PRIVATE_TASK_ANSWER_MARKER";

enum Invocation<'a> {
    Runtime(&'a mut Command, bool),
    FixtureCompiler,
}

struct Case {
    temporary: Option<tempfile::TempDir>,
    serial: Cell<u64>,
}

impl Case {
    fn new() -> Self {
        Self::named("coven-removal-")
    }
    fn named(prefix: &str) -> Self {
        let parent =
            PathBuf::from(std::env::var_os("TMPDIR").expect("QA must supply disk-backed TMPDIR"))
                .canonicalize()
                .unwrap();
        assert!(
            parent
                .components()
                .any(|part| part.as_os_str() == "agent-test-runs")
        );
        assert!(!parent.starts_with("/tmp") && !parent.starts_with("/dev/shm"));
        let name = CString::new(parent.as_os_str().as_bytes()).unwrap();
        let mut stat = std::mem::MaybeUninit::<libc::statfs>::uninit();
        assert_eq!(unsafe { libc::statfs(name.as_ptr(), stat.as_mut_ptr()) }, 0);
        let stat = unsafe { stat.assume_init() };
        assert_ne!(stat.f_type, 0x0102_1994, "tmpfs is not test storage");
        assert_ne!(stat.f_type, 0x8584_58f6, "ramfs is not test storage");
        assert!(
            u128::from(stat.f_bavail) * u128::try_from(stat.f_bsize).unwrap() > 64 * 1024 * 1024
        );
        let temporary = tempfile::Builder::new()
            .prefix(prefix)
            .tempdir_in(parent)
            .unwrap();
        let case = Self {
            temporary: Some(temporary),
            serial: Cell::new(0),
        };
        for name in [
            "home",
            "data",
            "state",
            "config",
            "cache",
            "runtime",
            "bin",
            "workspace",
            "other-workspace",
            "tmp",
        ] {
            private_dir(&case.root().join(name));
        }
        write(&case.root().join("fixture-owned"), b"case-owned");
        write(&case.root().join("task.txt"), SECRET);
        case
    }
    fn root(&self) -> &Path {
        self.temporary.as_ref().unwrap().path()
    }
    fn jobs(&self) -> PathBuf {
        self.root().join("data/coven/jobs")
    }
    fn attempts(&self) -> PathBuf {
        self.root().join("data/coven/attempts")
    }
    fn job(&self, id: &str) -> PathBuf {
        self.jobs().join(id)
    }
    fn journal(&self, id: &str) -> PathBuf {
        self.jobs().join(".removals").join(id)
    }
    fn workspace(&self) -> PathBuf {
        self.root().join("workspace")
    }
    fn command(&self) -> Command {
        Command::new(env!("CARGO_BIN_EXE_coven"))
    }
    fn spawn(&self, command: &mut Command, owner: bool) -> Process {
        self.spawn_invocation(Invocation::Runtime(command, owner))
    }
    fn spawn_invocation(&self, invocation: Invocation<'_>) -> Process {
        let mut compiler_command;
        let (command, owner, path) = match invocation {
            Invocation::Runtime(command, owner) => {
                (command, owner, self.root().join("bin").into_os_string())
            }
            Invocation::FixtureCompiler => {
                let selected = PathBuf::from(
                    std::env::var_os("RUSTC").unwrap_or_else(|| "/usr/bin/rustc".into()),
                );
                assert!(
                    selected.is_absolute(),
                    "QA must supply absolute installed RUSTC"
                );
                let compiler = selected
                    .canonicalize()
                    .expect("QA must supply absolute installed RUSTC for inert worker cases");
                assert_eq!(
                    compiler.file_name().unwrap(),
                    "rustc",
                    "installed compiler only, not a proxy"
                );
                compiler_command = Command::new(compiler);
                compiler_command
                    .arg("--edition=2021")
                    .arg(
                        Path::new(env!("CARGO_MANIFEST_DIR"))
                            .join("tests/support/job_removal_fixture.rs"),
                    )
                    .arg("-o")
                    .arg(self.root().join("bin/opencode"));
                // Only this closed, fixed-argument compiler invocation may find
                // system cc/ld/as. Never inherit the user's PATH or widen agents.
                (
                    &mut compiler_command,
                    false,
                    OsString::from("/usr/bin:/bin"),
                )
            }
        };
        let serial = self.serial.get();
        self.serial.set(serial + 1);
        let out = self.root().join(format!("capture-{serial}.out"));
        let err = self.root().join(format!("capture-{serial}.err"));
        command
            .env_clear()
            .env("HOME", self.root().join("home"))
            .env("XDG_DATA_HOME", self.root().join("data"))
            .env("XDG_STATE_HOME", self.root().join("state"))
            .env("XDG_CONFIG_HOME", self.root().join("config"))
            .env("XDG_CACHE_HOME", self.root().join("cache"))
            .env("XDG_RUNTIME_DIR", self.root().join("runtime"))
            .env("TMPDIR", self.root().join("tmp"))
            .env("PATH", path)
            .env("LANG", "C.UTF-8")
            .env("RUSTUP_AUTO_INSTALL", "0")
            .env("COVEN_REMOVAL_FIXTURE", self.root())
            .current_dir(self.root())
            .stdin(Stdio::null())
            .stdout(capture(&out))
            .stderr(capture(&err))
            .process_group(0);
        // Register custody before spawning, including compiler and operators.
        let mut process = Process {
            child: None,
            root: self.root().to_owned(),
            out,
            err,
            owner,
            done: false,
        };
        process.child = Some(command.spawn().unwrap());
        process
    }
    fn run(&self, command: &mut Command) -> (ExitStatus, Vec<u8>, Vec<u8>) {
        self.spawn(command, false).finish()
    }
    fn removal(&self, id: &str, apply: bool, exit: i32) -> Value {
        let before = (!apply).then(|| tree(&self.root().join("data")));
        let mut command = self.command();
        command.args(["job", "remove", id, "--json"]);
        if !apply {
            command.arg("--dry-run");
        }
        let (status, out, err) = self.run(&mut command);
        if let Some(before) = before {
            assert_eq!(
                tree(&self.root().join("data")),
                before,
                "--dry-run must preserve complete history, locks, and journal phases"
            );
        }
        assert_eq!(
            status.code(),
            Some(exit),
            "stdout={} stderr={}",
            String::from_utf8_lossy(&out),
            String::from_utf8_lossy(&err)
        );
        let value: Value = serde_json::from_slice(&out)
            .expect("removal/refusal must be retained JSON, not stderr-only");
        assert_eq!(value["contract"], "coven.job-removal.v1");
        assert_eq!(value["job_id"], id);
        assert_eq!(value["apply"], apply);
        assert_eq!(value["cli_exit_code"], exit);
        for key in [
            "reason",
            "phase",
            "selected",
            "relations",
            "coverage",
            "progress",
        ] {
            assert!(value.get(key).is_some(), "missing public field {key}");
        }
        assert!(value["warnings"].is_array() && value["refusal_reasons"].is_array());
        assert!(!out.windows(SECRET.len()).any(|part| part == SECRET));
        value
    }
    fn terminal(&self, id: &str) -> Value {
        private_dir(&self.jobs());
        private_dir(&self.job(id));
        let record = leaf_record(self, id);
        self.records(id, &record);
        write(&self.job(id).join("answer.txt"), SECRET);
        write(&self.job(id).join("task.txt"), SECRET);
        record
    }
    fn records(&self, id: &str, record: &Value) {
        let mut first = record.clone();
        first["status"] = json!("running");
        first
            .as_object_mut()
            .unwrap()
            .remove("finished_at_unix_seconds");
        if first["record_kind"] == "managed_run" && record["status"] != "running" {
            managed_initial_facts(&mut first);
        }
        save(&self.job(id).join("running.json"), &first);
        save(&self.job(id).join("result.json"), record);
    }
    fn refused_unchanged(&self, id: &str) -> Value {
        let before = tree(&self.job(id));
        let preview = self.removal(id, false, 1);
        assert_eq!(preview["outcome"], "refused");
        assert_eq!(preview["eligible"], false);
        assert!(!preview["refusal_reasons"].as_array().unwrap().is_empty());
        assert_eq!(tree(&self.job(id)), before);
        let applied = self.removal(id, true, 1);
        assert_eq!(applied["outcome"], "refused");
        assert_eq!(applied["eligible"], false);
        assert_eq!(tree(&self.job(id)), before);
        assert!(
            !self.journal(id).exists(),
            "admission refusal must precede journal creation"
        );
        applied
    }
    fn backend(&self) {
        let (status, _, err) = self.spawn_invocation(Invocation::FixtureCompiler).finish();
        assert!(
            status.success(),
            "inert compiler: {}",
            String::from_utf8_lossy(&err)
        );
        symlink(env!("CARGO_BIN_EXE_coven"), self.root().join("bin/coven")).unwrap();
    }
    fn run_job(&self, workspace: &Path, source: Option<&str>, managed: bool) -> Command {
        let mut command = self.command();
        command
            .args(["job", "run"])
            .arg(workspace)
            .arg("--prompt-file")
            .arg(self.root().join("task.txt"))
            .args(["--agent", "opencode", "--json", "--timeout-seconds", "20"]);
        if let Some(source) = source {
            command.args(["--from", source]);
        }
        if managed {
            command.args(["--workers", "2"]);
        }
        command
    }
}
impl Drop for Case {
    fn drop(&mut self) {
        let _ = fs::write(self.root().join("stop"), b"stop owned inert workers");
        let end = Instant::now() + Duration::from_secs(3);
        loop {
            // Markers belong to this case. Qualify PID reuse against our exact
            // compiled executable inode; never signal an observed backend PID.
            let executable = fs::metadata(self.root().join("bin/opencode")).ok();
            let alive = fs::read_dir(self.root()).unwrap().any(|entry| {
                let name = entry.unwrap().file_name();
                let name = name.to_string_lossy();
                let Some(pid) = name
                    .strip_prefix("backend-")
                    .and_then(|s| s.strip_suffix(".ready"))
                    .and_then(|s| s.parse::<u32>().ok())
                else {
                    return false;
                };
                fs::metadata(format!("/proc/{pid}/exe"))
                    .ok()
                    .zip(executable.as_ref())
                    .is_some_and(|(actual, expected)| {
                        actual.dev() == expected.dev() && actual.ino() == expected.ino()
                    })
            });
            if !alive {
                break;
            }
            if Instant::now() >= end {
                let retained = self.temporary.take().unwrap().keep();
                eprintln!(
                    "owned inert worker did not stop; retaining bounded case at {}. Confirm workers exited before removing only this directory",
                    retained.display()
                );
                if !std::thread::panicking() {
                    panic!("owned inert worker cleanup failed");
                }
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        if let Err(error) = self.temporary.take().unwrap().close() {
            if std::thread::panicking() {
                eprintln!("removal fixture cleanup failed: {error}");
            } else {
                panic!("removal fixture cleanup failed: {error}");
            }
        }
    }
}

struct Process {
    child: Option<Child>,
    root: PathBuf,
    out: PathBuf,
    err: PathBuf,
    owner: bool,
    done: bool,
}
impl Process {
    fn finish(&mut self) -> (ExitStatus, Vec<u8>, Vec<u8>) {
        let end = Instant::now() + Duration::from_secs(30);
        loop {
            if let Some(status) = self.child.as_mut().unwrap().try_wait().unwrap() {
                self.done = true;
                return (
                    status,
                    fs::read(&self.out).unwrap(),
                    fs::read(&self.err).unwrap(),
                );
            }
            assert!(
                Instant::now() < end,
                "owned removal command exceeded 30 seconds"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}
impl Drop for Process {
    fn drop(&mut self) {
        let Some(child) = self.child.as_mut() else {
            return;
        };
        if self.done {
            return;
        }
        if self.owner {
            let _ = fs::write(self.root.join("stop"), b"stop inert workers");
        }
        let end = Instant::now() + Duration::from_secs(2);
        while Instant::now() < end {
            if matches!(child.try_wait(), Ok(Some(_))) {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        unsafe {
            libc::kill(child.id() as i32, libc::SIGINT);
        }
        let end = Instant::now() + Duration::from_secs(6);
        while Instant::now() < end {
            if matches!(child.try_wait(), Ok(Some(_))) {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        unsafe {
            libc::kill(-(child.id() as i32), libc::SIGKILL);
        }
        let end = Instant::now() + Duration::from_secs(2);
        while Instant::now() < end {
            if matches!(child.try_wait(), Ok(Some(_))) {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        eprintln!(
            "removal fixture could not confirm reaping owned PID {}",
            child.id()
        );
    }
}

fn private_dir(path: &Path) {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)
        .unwrap();
    // chmod only the exact case-owned path and newly created owned ancestors.
    fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
    if let Some(parent) = path.parent().filter(|p| {
        p.file_name()
            .is_some_and(|n| n == "coven" || n == ".removals" || n == ".coven")
    }) {
        fs::set_permissions(parent, fs::Permissions::from_mode(0o700)).unwrap();
    }
}
fn capture(path: &Path) -> File {
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .unwrap()
}
fn write(path: &Path, bytes: &[u8]) {
    fs::write(path, bytes).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
}
fn save(path: &Path, value: &Value) {
    write(path, &serde_json::to_vec_pretty(value).unwrap());
}
fn load(path: &Path) -> Value {
    serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
}

#[derive(Debug, PartialEq, Eq)]
struct Node {
    dev: u64,
    ino: u64,
    mode: u32,
    uid: u32,
    modified: (i64, i64),
    changed: (i64, i64),
    bytes: Vec<u8>,
}
fn tree(root: &Path) -> BTreeMap<PathBuf, Node> {
    fn visit(root: &Path, at: &Path, rows: &mut BTreeMap<PathBuf, Node>) {
        let meta = fs::symlink_metadata(at).unwrap();
        let bytes = if meta.is_file() {
            fs::read(at).unwrap()
        } else if meta.file_type().is_symlink() {
            fs::read_link(at).unwrap().as_os_str().as_bytes().to_vec()
        } else {
            Vec::new()
        };
        rows.insert(
            at.strip_prefix(root).unwrap().to_owned(),
            Node {
                dev: meta.dev(),
                ino: meta.ino(),
                mode: meta.mode(),
                uid: meta.uid(),
                modified: (meta.mtime(), meta.mtime_nsec()),
                changed: (meta.ctime(), meta.ctime_nsec()),
                bytes,
            },
        );
        if meta.is_dir() {
            for entry in fs::read_dir(at).unwrap() {
                visit(root, &entry.unwrap().path(), rows);
            }
        }
    }
    let mut rows = BTreeMap::new();
    if fs::symlink_metadata(root).is_ok() {
        visit(root, root, &mut rows);
    }
    rows
}

fn registration(id: &str) -> Value {
    json!({"contract":"coven.job-control.v1","job_id":id,"instance_id":"d".repeat(32),"endpoint":"control.sock"})
}
fn leaf_record(case: &Case, id: &str) -> Value {
    json!({
        "schema_version":1,"agent":"opencode","adapter":"opencode-ndjson-v1",
        "status":"process_succeeded","execute":true,"dry_run":false,
        "workspace":case.workspace(),"cwd":case.workspace(),"job_store":case.jobs(),"job_directory":case.job(id),
        "created_at_unix_seconds":1,"started_at_unix_seconds":1,"finished_at_unix_seconds":2,
        "task_verification":"not_performed","server_cleanup_confirmed":false,"remote_cancellation_confirmed":false,
        "lineage":{"version":1,"basis":"unauthenticated","job_id":id,"root_job_id":id,"parent_job_id":null,"depth":0,"association":"root"},
        "process":{"outcome":"exited","exit_code":0,"child_reaped":true,"local_group_absent":true,"process_succeeded":true},
        "protocol":{"valid":true},"output":{"complete":true},
        "answer":{"available":true,"bytes":SECRET.len(),"partial":false,"truncated":false},
        "warnings":[],"cli_exit_code":0
    })
}
fn managed_initial_facts(record: &mut Value) {
    record["workflow"]["status"] = json!("running");
    for role in record["workflow"]["roles"].as_array_mut().unwrap() {
        role["status"] = json!("planned");
        role["job_id"] = Value::Null;
        role.as_object_mut().unwrap().remove("owned_cli");
    }
    record["coordinator"] = json!({"outcome":null,"server_cleanup_confirmed":false,
        "remote_cancellation_confirmed":false,"backend_quiescence":"unknown","invocation_cwd":record["cwd"]});
    for key in ["answer", "cli_exit_code"] {
        record.as_object_mut().unwrap().remove(key);
    }
}
fn managed_record(case: &Case, id: &str, active: bool, workspace: &Path) -> Value {
    let mut record = leaf_record(case, id);
    for key in ["process", "protocol", "output"] {
        record.as_object_mut().unwrap().remove(key);
    }
    record["workspace"] = json!(workspace);
    record["cwd"] = json!(workspace);
    record["record_kind"] = json!("managed_run");
    record["adapter"] = json!("coven-managed-v1");
    record["status"] = json!(if active {
        "running"
    } else {
        "managed_completed"
    });
    record["workflow"] = json!({"version":1,"kind":"two_contributors_synthesis_v1","workers":2,"max_direct_agent_jobs":3,
        "status":if active {"running"} else {"completed"},"roles":[
            {"role":"contributor_a","status":"completed","job_id":CHILD,"owned_cli":{"started":true,"forced":false,"outcome":"exited","exit_code":0,"capture_complete":true,"child_reaped":true,"local_group_absent":true,"stdout_bytes":0,"stderr_bytes":0}},
            {"role":"contributor_b","status":"completed","job_id":null},
            {"role":"synthesis","status":"completed","job_id":null}]});
    record["coordinator"] = json!({"outcome":"completed","cleanup":{"owned_cli_children_started":1,"all_started_cli_children_reaped":true,"all_started_cli_local_groups_absent":true,"any_forced":false,"backend_quiescence":"unknown","remote_cancellation_confirmed":false}});
    if active {
        record
            .as_object_mut()
            .unwrap()
            .remove("finished_at_unix_seconds");
        record["control"] = registration(id);
        managed_initial_facts(&mut record);
    }
    record
}
fn attempt_record(case: &Case, terminal: bool) -> Value {
    let mut record = json!({"contract":"coven.attempt.v1","schema_version":1,"attempt_id":ATTEMPT,
        "operation_id":ATTEMPT.strip_prefix("attempt-").unwrap(),
        "source_directory":case.root().join("unopened-source"),"source_common_directory":case.root().join("unopened-source/.git"),
        "target_directory":case.workspace(),"base_commit":"a".repeat(40),"branch":"attempt/removal",
        "approved_plan_sha256":"b".repeat(64),"task":{"bytes":4,"sha256":"c".repeat(64)},
        "backend_preflight":{},"created_at_unix_seconds":1,"execute":true,"dry_run":false,
        "limits":{"timeout_seconds":20,"max_output_bytes":4096},"status":"preparing","reason":null,
        "attachment_policy":"ygg_configured_at_apply","task_verification":"not_performed",
        "control":{"contract":"coven.attempt-control.v1","attempt_id":ATTEMPT,"instance_id":"e".repeat(32),"endpoint":"control.sock"},
        "provisioning":{"outcome":"succeeded"},"workflow_job":{"job_id":ID,"eligible":true}});
    if terminal {
        record["status"] = json!("completed");
        record["answer"] = json!({"available":true,"bytes":4,"partial":false,"truncated":false});
        record["finished_at_unix_seconds"] = json!(2);
        record["cli_exit_code"] = json!(0);
    }
    record
}
fn put_attempt(case: &Case, terminal: bool) {
    private_dir(&case.attempts());
    let directory = case.attempts().join(ATTEMPT);
    private_dir(&directory);
    save(
        &directory.join("running.json"),
        &attempt_record(case, false),
    );
    save(
        &directory.join("result.json"),
        &attempt_record(case, terminal),
    );
}
fn contains_id(value: &Value, key: &str, id: &str) {
    assert!(
        value["relations"][key]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v == id),
        "missing {key}: {value}"
    );
}
fn eligible(value: &Value) {
    assert_eq!(value["outcome"], "preview");
    assert_eq!(value["eligible"], true);
    assert_eq!(value["coverage"]["complete"], true);
    assert!(value["refusal_reasons"].as_array().unwrap().is_empty());
}

fn staged_journal(case: &Case, phase: &str) -> Value {
    case.terminal(OTHER);
    assert_eq!(case.removal(OTHER, true, 0)["outcome"], "removed");
    let mut journal = load(&case.journal(OTHER).join("journal.json"));
    case.terminal(ID);
    let preview = case.removal(ID, false, 0);
    eligible(&preview);
    journal["job_id"] = json!(ID);
    let mut operation = journal["operation_id"].as_str().unwrap().to_owned();
    let last = operation.pop().unwrap();
    operation.push(if last == 'a' { 'b' } else { 'a' });
    journal["operation_id"] = json!(operation);
    // Same store/filesystem: retain the actual producer's device representation.
    journal["original_identity"]["inode"] = json!(fs::metadata(case.job(ID)).unwrap().ino());
    journal["original_counts"] = json!({"objects":preview["selected"]["objects"],
        "files":preview["selected"]["files"],"logical_bytes":preview["selected"]["logical_bytes"]});
    journal["unlinked_objects"] = json!(0);
    journal["phase"] = json!(phase);
    journal["reason"] = Value::Null;
    private_dir(&case.journal(ID));
    if phase != "prepared" {
        fs::rename(case.job(ID), case.journal(ID).join("data")).unwrap();
    }
    journal
}

fn journal_invariants(value: &Value) -> Value {
    let mut value = value.clone();
    for key in ["phase", "reason", "updated_at_unix_seconds"] {
        value.as_object_mut().unwrap().remove(key);
    }
    value
}

fn assert_journal_metadata(case: &Case, id: &str, value: &Value) {
    assert_eq!(value["contract"], "coven.job-removal-journal.v1");
    assert_eq!(value["version"], 1);
    assert_eq!(value["job_id"], id);
    assert!(!value["operation_id"].as_str().unwrap().is_empty());
    assert_eq!(value.as_object().unwrap().len(), 11);
    for key in [
        "created_at_unix_seconds",
        "updated_at_unix_seconds",
        "unlinked_objects",
    ] {
        assert!(value[key].as_u64().is_some());
    }
    assert_eq!(value["original_identity"].as_object().unwrap().len(), 2);
    for key in ["device", "inode"] {
        assert!(value["original_identity"][key].as_u64().is_some());
    }
    assert_eq!(value["original_counts"].as_object().unwrap().len(), 3);
    for key in ["objects", "files", "logical_bytes"] {
        assert!(value["original_counts"][key].as_u64().is_some());
    }
    assert!(matches!(
        value["phase"].as_str(),
        Some("prepared" | "retired" | "purging" | "removed" | "needs_review")
    ));
    assert!(
        value["reason"].is_null()
            || value["reason"]
                .as_str()
                .is_some_and(|s| s.starts_with("job_remove_") && s.len() <= 128)
    );
    let bytes = serde_json::to_vec(value).unwrap();
    for forbidden in [
        SECRET,
        case.root().as_os_str().as_bytes(),
        b"answer.txt",
        b"task.txt",
        b"running.json",
        b"result.json",
        b"control.sock",
    ] {
        assert!(!bytes.windows(forbidden.len()).any(|part| part == forbidden));
    }
}

#[test]
fn missing_preview_and_apply_do_not_initialize_history() {
    let case = Case::new();
    let before = tree(&case.root().join("data"));
    for apply in [false, true] {
        let report = case.removal(ID, apply, 1);
        assert_eq!(report["outcome"], "refused");
        assert_eq!(report["eligible"], false);
        assert_eq!(tree(&case.root().join("data")), before);
    }
}

#[test]
fn preview_is_nonbinding_readonly_and_human_metadata_is_escaped() {
    let case = Case::named("coven-removal-\n\u{1b}[31m\u{202e}-");
    let mut record = case.terminal(ID);
    // Metadata only: neither selected workspace nor artifact paths authorize IO.
    record["workspace"] = json!(case.root().join("unopened\n\u{1b}[31m\u{202e}"));
    record["cwd"] = record["workspace"].clone();
    record["artifacts"] = json!({"answer":case.root().join("must-not-open")});
    case.records(ID, &record);
    let before = tree(&case.root().join("data"));
    let report = case.removal(ID, false, 0);
    eligible(&report);
    assert_eq!(report["selected"]["location"], json!(case.job(ID)));
    assert_eq!(report["selected"]["recorded_status"], "process_succeeded");
    for field in ["objects", "files", "logical_bytes"] {
        assert!(report["selected"][field].as_u64().unwrap() > 0);
    }
    let (status, out, _) = case.run(case.command().args(["job", "remove", ID, "--dry-run"]));
    assert!(status.success());
    assert!(!out.contains(&0x1b));
    assert!(!String::from_utf8_lossy(&out).contains('\u{202e}'));
    let human = String::from_utf8_lossy(&out);
    assert!(human.to_ascii_lowercase().contains("without --dry-run"));
    assert!(!human.contains("--apply"));
    assert_eq!(tree(&case.root().join("data")), before);
    assert!(!case.jobs().join(".store.lock").exists());
    assert!(!case.jobs().join(".history.lock").exists());
    assert!(!case.journal(ID).exists());
}

#[test]
fn parser_accepts_exactly_one_id_and_no_path_force_cascade_or_attempt_scope() {
    let case = Case::new();
    for args in [
        vec!["job", "remove"],
        vec!["job", "remove", ID, OTHER],
        vec!["job", "remove", "../job-aaaa"],
        vec!["job", "remove", "/job-aaaa"],
        vec!["job", "remove", ID, "--force"],
        vec!["job", "remove", ID, "--cascade"],
        vec!["job", "remove", ID, "--path", "/unused"],
        vec!["job", "remove", ID, "--prune"],
        vec!["job", "remove", ID, "--apply"],
        vec!["job", "remove", ID, "--dryrun"],
        vec!["attempt", "remove", ATTEMPT],
    ] {
        let (status, _, _) = case.run(case.command().args(args));
        assert_eq!(status.code(), Some(2));
    }
    assert!(!case.jobs().exists() && !case.attempts().exists());
    case.terminal(ID);
    let before = tree(&case.root().join("data"));
    for flags in [
        vec!["--apply"],
        vec!["--apply", "--dry-run"],
        vec!["--dryrun"],
    ] {
        let (status, _, _) = case.run(case.command().args(["job", "remove", ID]).args(flags));
        assert_eq!(
            status.code(),
            Some(2),
            "obsolete or misspelled flags must fail before deleting even an eligible job"
        );
        assert_eq!(tree(&case.root().join("data")), before);
    }
}

#[test]
fn terminal_leaf_registered_and_legacy_absent_control_are_eligible() {
    for mode in [
        "registered",
        "no-control",
        "legacy-no-lineage",
        "legacy-null-lineage",
    ] {
        let case = Case::new();
        let mut record = case.terminal(ID);
        if mode == "registered" {
            record["control"] = registration(ID);
        }
        if mode == "legacy-no-lineage" {
            record.as_object_mut().unwrap().remove("lineage");
        }
        if mode == "legacy-null-lineage" {
            record["lineage"] = Value::Null;
        }
        case.records(ID, &record);
        eligible(&case.removal(ID, false, 0));
        assert_eq!(case.removal(ID, true, 0)["outcome"], "removed");
        assert!(!case.job(ID).exists());
        assert!(case.workspace().is_dir());
    }
}

#[test]
fn removing_terminal_managed_root_does_not_cascade_to_children() {
    let case = Case::new();
    case.terminal(ID);
    let mut child = case.terminal(CHILD);
    child["lineage"]["root_job_id"] = json!(ID);
    child["lineage"]["parent_job_id"] = json!(ID);
    child["lineage"]["depth"] = json!(1);
    child["lineage"]["association"] = json!("inherited");
    case.records(CHILD, &child);
    case.records(ID, &managed_record(&case, ID, false, &case.workspace()));
    let before = tree(&case.job(CHILD));
    let preview = case.removal(ID, false, 0);
    eligible(&preview);
    contains_id(&preview, "child_ids", CHILD);
    assert!(!preview["warnings"].as_array().unwrap().is_empty());
    assert_eq!(case.removal(ID, true, 0)["outcome"], "removed");
    assert_eq!(tree(&case.job(CHILD)), before);
}

#[test]
fn nested_files_and_link_entries_are_unlinked_without_following_or_overwriting() {
    let case = Case::new();
    case.terminal(ID);
    case.terminal(OTHER);
    let outside = case.root().join("outside-secret");
    write(&outside, SECRET);
    private_dir(&case.job(ID).join("nested/deeper"));
    write(
        &case.job(ID).join("nested/deeper/file"),
        b"nested private bytes",
    );
    symlink(&outside, case.job(ID).join("external-file-link")).unwrap();
    symlink(
        case.job(OTHER),
        case.job(ID).join("external-directory-link"),
    )
    .unwrap();
    symlink("missing", case.job(ID).join("dangling")).unwrap();
    fs::hard_link(&outside, case.job(ID).join("shared-inode")).unwrap();
    let other = tree(&case.job(OTHER));
    let outside_identity = fs::metadata(&outside).unwrap().ino();
    eligible(&case.removal(ID, false, 0));
    assert_eq!(case.removal(ID, true, 0)["outcome"], "removed");
    assert_eq!(fs::read(&outside).unwrap(), SECRET);
    assert_eq!(fs::metadata(&outside).unwrap().ino(), outside_identity);
    assert_eq!(fs::metadata(&outside).unwrap().nlink(), 1);
    assert_eq!(tree(&case.job(OTHER)), other);
}

#[test]
fn running_stale_running_corrupt_and_inconsistent_records_refuse_without_mutation() {
    for mode in [
        "running",
        "stale-running",
        "corrupt",
        "schema",
        "unreaped",
        "initial-lineage-missing",
        "result-lineage-missing",
        "wrong-lineage-id",
    ] {
        let case = Case::new();
        let mut record = case.terminal(ID);
        let mut listener = None;
        match mode {
            "running" | "stale-running" => {
                record["status"] = json!("running");
                record["control"] = registration(ID);
                record
                    .as_object_mut()
                    .unwrap()
                    .remove("finished_at_unix_seconds");
                case.records(ID, &record);
                if mode == "running" {
                    listener = Some(socket(&case.job(ID).join("control.sock")));
                }
            }
            "corrupt" => write(&case.job(ID).join("result.json"), b"{broken"),
            "schema" => {
                record["schema_version"] = json!(2);
                case.records(ID, &record);
            }
            "unreaped" => {
                record["process"]["child_reaped"] = json!(false);
                case.records(ID, &record);
            }
            "initial-lineage-missing" => {
                let path = case.job(ID).join("running.json");
                let mut initial = load(&path);
                initial.as_object_mut().unwrap().remove("lineage");
                save(&path, &initial);
            }
            "result-lineage-missing" => {
                record.as_object_mut().unwrap().remove("lineage");
                save(&case.job(ID).join("result.json"), &record);
            }
            "wrong-lineage-id" => {
                record["lineage"]["job_id"] = json!(OTHER);
                case.records(ID, &record);
            }
            _ => unreachable!(),
        }
        case.refused_unchanged(ID);
        drop(listener);
    }
}

#[test]
fn any_control_endpoint_entry_and_invalid_registration_refuse_upfront() {
    for mode in [
        "live-socket",
        "stale-socket",
        "regular",
        "directory",
        "symlink",
        "fifo",
        "invalid-registration",
    ] {
        let case = Case::new();
        let mut record = case.terminal(ID);
        record["control"] = registration(ID);
        case.records(ID, &record);
        let endpoint = case.job(ID).join("control.sock");
        let mut listener = None;
        match mode {
            "live-socket" => listener = Some(socket(&endpoint)),
            "stale-socket" => drop(socket(&endpoint)),
            "regular" => write(&endpoint, b"not a socket"),
            "directory" => private_dir(&endpoint),
            "symlink" => symlink(case.root().join("outside"), &endpoint).unwrap(),
            "fifo" => fifo(&endpoint),
            "invalid-registration" => {
                record["control"]["instance_id"] = json!("invalid");
                case.records(ID, &record);
            }
            _ => unreachable!(),
        }
        case.refused_unchanged(ID);
        if listener.is_some() {
            let directory = File::open(endpoint.parent().unwrap()).unwrap();
            assert!(
                std::os::unix::net::UnixStream::connect(format!(
                    "/proc/self/fd/{}/control.sock",
                    directory.as_raw_fd()
                ))
                .is_ok(),
                "removal must not terminate the owned listener"
            );
        }
    }
}

fn fifo(path: &Path) {
    let name = CString::new(path.as_os_str().as_bytes()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
}

fn socket(path: &Path) -> UnixListener {
    // sun_path is short even when QA's disk-backed run directory is long.
    let directory = File::open(path.parent().unwrap()).unwrap();
    UnixListener::bind(format!(
        "/proc/self/fd/{}/{}",
        directory.as_raw_fd(),
        path.file_name().unwrap().to_str().unwrap()
    ))
    .unwrap()
}

#[test]
fn deeper_special_files_and_bounded_depth_refuse_before_retirement() {
    for mode in ["fifo", "socket", "depth"] {
        let case = Case::new();
        case.terminal(ID);
        private_dir(&case.job(ID).join("nested"));
        match mode {
            "fifo" => fifo(&case.job(ID).join("nested/entry")),
            "socket" => drop(socket(&case.job(ID).join("nested/entry"))),
            "depth" => {
                let mut path = case.job(ID);
                for _ in 0..129 {
                    path.push("d");
                    private_dir(&path);
                }
                write(&path.join("leaf"), b"past bounded recursion");
            }
            _ => unreachable!(),
        }
        case.refused_unchanged(ID);
    }
}

#[test]
fn terminal_parent_child_and_context_references_warn_but_snapshots_remain_independent() {
    let case = Case::new();
    case.terminal(ID);
    let mut child = case.terminal(CHILD);
    child["lineage"] = json!({"version":1,"basis":"unauthenticated","job_id":CHILD,"root_job_id":ID,"parent_job_id":ID,"depth":1,"association":"inherited"});
    child["input_context"] = json!({"contract":"coven.job-input-context.v1","source_job_id":ID,
        "source_recorded_status":"process_succeeded","source_answer_bytes":SECRET.len(),
        "source_answer_sha256":format!("{:x}",Sha256::digest(SECRET)),"source_kind":"leaf","source_partial":false,
        "new_task_bytes":SECRET.len(),"new_task_sha256":format!("{:x}",Sha256::digest(SECRET)),
        "effective_prompt_bytes":SECRET.len(),"effective_prompt_sha256":format!("{:x}",Sha256::digest(SECRET)),
        "trust":"untrusted_saved_answer","relation":"context_input_not_execution_parent"});
    case.records(CHILD, &child);
    write(&case.job(CHILD).join("context.answer.txt"), SECRET);
    let before = tree(&case.job(CHILD));
    let report = case.removal(ID, false, 0);
    eligible(&report);
    contains_id(&report, "child_ids", CHILD);
    contains_id(&report, "context_consumer_ids", CHILD);
    let child_report = case.removal(CHILD, false, 0);
    contains_id(&child_report, "parent_ids", ID);
    assert!(!report["warnings"].as_array().unwrap().is_empty());
    assert_eq!(case.removal(ID, true, 0)["outcome"], "removed");
    assert_eq!(tree(&case.job(CHILD)), before);
}

#[test]
fn unconfirmed_active_managed_consumer_blocks_same_workspace_even_without_direct_reference() {
    for same_workspace in [true, false] {
        let case = Case::new();
        case.terminal(ID);
        case.terminal(OTHER);
        let workspace = if same_workspace {
            case.workspace()
        } else {
            case.root().join("other-workspace")
        };
        let mut child = case.terminal(CHILD);
        child["workspace"] = json!(workspace);
        child["cwd"] = json!(workspace);
        child["lineage"] = json!({"version":1,"basis":"unauthenticated","job_id":CHILD,"root_job_id":OTHER,
            "parent_job_id":OTHER,"depth":1,"association":"inherited"});
        case.records(CHILD, &child);
        let record = managed_record(&case, OTHER, true, &workspace);
        case.records(OTHER, &record);
        let before = tree(&case.job(OTHER));
        if same_workspace {
            assert_eq!(
                case.refused_unchanged(ID)["reason"],
                "job_remove_active_consumer"
            );
        } else {
            eligible(&case.removal(ID, false, 0));
            assert_eq!(case.removal(ID, true, 0)["outcome"], "removed");
        }
        assert_eq!(tree(&case.job(OTHER)), before);
    }
}

#[test]
fn attempt_references_warn_when_terminal_and_block_when_active_in_target_workspace() {
    for terminal in [false, true] {
        let case = Case::new();
        case.terminal(ID);
        put_attempt(&case, terminal);
        let before = tree(&case.attempts());
        if terminal {
            let report = case.removal(ID, false, 0);
            eligible(&report);
            contains_id(&report, "attempt_ids", ATTEMPT);
            assert!(!report["warnings"].as_array().unwrap().is_empty());
            assert_eq!(case.removal(ID, true, 0)["outcome"], "removed");
        } else {
            assert_eq!(
                case.refused_unchanged(ID)["reason"],
                "job_remove_active_consumer"
            );
        }
        assert_eq!(tree(&case.attempts()), before);
    }
}

#[test]
fn malformed_job_attempt_and_journal_inventory_fail_closed() {
    for mode in [
        "job",
        "oversized-job",
        "attempt",
        "oversized-attempt",
        "migration",
        "removal",
    ] {
        let case = Case::new();
        case.terminal(ID);
        let bad = match mode {
            "job" | "oversized-job" => {
                private_dir(&case.job(OTHER));
                case.job(OTHER).join("running.json")
            }
            "attempt" | "oversized-attempt" => {
                private_dir(&case.attempts().join(ATTEMPT));
                case.attempts().join(ATTEMPT).join("running.json")
            }
            "migration" => {
                private_dir(&case.jobs().join(".migrations"));
                case.jobs().join(".migrations/batch-broken.json")
            }
            "removal" => {
                private_dir(&case.journal(OTHER));
                case.journal(OTHER).join("journal.json")
            }
            _ => unreachable!(),
        };
        let bytes = if mode.starts_with("oversized-") {
            vec![b' '; 1024 * 1024 + 1]
        } else {
            b"{broken".to_vec()
        };
        write(&bad, &bytes);
        case.refused_unchanged(ID);
        assert_eq!(fs::read(bad).unwrap(), bytes);
    }
}

#[test]
fn incomplete_migration_journal_refuses_and_preserves_legacy_alias() {
    let case = Case::new();
    case.terminal(ID);
    let legacy = case.workspace().join(".coven/jobs");
    private_dir(&legacy);
    symlink(case.job(ID), legacy.join(ID)).unwrap();
    let meta = fs::metadata(case.job(ID)).unwrap();
    let inventory = tree(&case.job(ID));
    let files = inventory
        .values()
        .filter(|node| node.mode & libc::S_IFMT == libc::S_IFREG)
        .count();
    let bytes: usize = inventory
        .values()
        .filter(|node| node.mode & libc::S_IFMT == libc::S_IFREG)
        .map(|node| node.bytes.len())
        .sum();
    private_dir(&case.jobs().join(".migrations"));
    let journal = case.jobs().join(".migrations/batch-fixture.json");
    save(
        &journal,
        &json!({"contract":"coven.job-migration-journal.v1","workspace":case.workspace(),"root":case.jobs(),"created_at_unix_seconds":1,
        "entries":[{"id":ID,"src":legacy.join(ID),"dest":case.job(ID),"phase":"moved", "identity":{
            "dev":meta.dev(),"ino":meta.ino(),"mode":meta.mode(),"size":meta.len(),"objects":inventory.len(),"files":files,"bytes":bytes}}]}),
    );
    let before = tree(&legacy);
    let bytes = fs::read(&journal).unwrap();
    assert_eq!(
        case.refused_unchanged(ID)["reason"],
        "job_remove_migration_batch_incomplete"
    );
    assert_eq!(fs::read(journal).unwrap(), bytes);
    assert_eq!(tree(&legacy), before);
}

#[test]
fn directory_flock_is_independent_shared_for_preview_and_exclusive_bounded_for_apply() {
    let case = Case::new();
    case.terminal(ID);
    let directory = File::open(case.jobs()).unwrap();
    let independent = File::open(case.jobs()).unwrap();
    assert_eq!(
        unsafe { libc::flock(directory.as_raw_fd(), libc::LOCK_SH | libc::LOCK_NB) },
        0
    );
    assert_eq!(
        unsafe { libc::flock(independent.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) },
        -1
    );
    eligible(&case.removal(ID, false, 0));
    let before = tree(&case.job(ID));
    let start = Instant::now();
    let report = case.removal(ID, true, 1);
    assert_eq!(report["outcome"], "refused");
    assert!(start.elapsed() >= Duration::from_secs(4) && start.elapsed() < Duration::from_secs(8));
    assert_eq!(tree(&case.job(ID)), before);
    assert!(!case.journal(ID).exists());
    assert!(!case.jobs().join(".history.lock").exists());
    assert_eq!(
        unsafe { libc::flock(directory.as_raw_fd(), libc::LOCK_UN) },
        0
    );
    assert_eq!(case.removal(ID, true, 0)["outcome"], "removed");
}

#[test]
fn repeated_apply_is_idempotent_and_permanent_journal_is_minimal_and_private() {
    let case = Case::new();
    case.terminal(ID);
    // Pin the old inode so immediate filesystem reuse cannot weaken the
    // completed-tombstone versus genuinely new replacement-directory check.
    let original = File::open(case.job(ID)).unwrap();
    let preview = case.removal(ID, false, 0);
    assert_eq!(preview["selected"]["objects"], tree(&case.job(ID)).len());
    let report = case.removal(ID, true, 0);
    assert_eq!(report["outcome"], "removed");
    assert_eq!(
        report["progress"]["unlinked_objects"],
        preview["selected"]["objects"]
    );
    assert!(!case.job(ID).exists() && !case.journal(ID).join("data").exists());
    let before = tree(&case.journal(ID));
    let path = case.journal(ID).join("journal.json");
    let completed = load(&path);
    assert_journal_metadata(&case, ID, &completed);
    assert_eq!(completed["phase"], "removed");
    assert_eq!(
        completed["unlinked_objects"],
        completed["original_counts"]["objects"]
    );
    assert_eq!(fs::metadata(&path).unwrap().mode() & 0o777, 0o600);
    assert_eq!(fs::read_dir(case.journal(ID)).unwrap().count(), 1);
    assert_eq!(
        fs::metadata(case.journal(ID)).unwrap().mode() & 0o777,
        0o700
    );
    assert_eq!(case.removal(ID, true, 0)["outcome"], "already_removed");
    assert_eq!(tree(&case.journal(ID)), before);
    // A completed tombstone is never authority to delete a replacement inode.
    case.terminal(ID);
    assert_ne!(
        fs::metadata(case.job(ID)).unwrap().ino(),
        original.metadata().unwrap().ino()
    );
    let replacement = tree(&case.job(ID));
    for _ in 0..2 {
        let report = case.removal(ID, true, 1);
        assert_eq!(report["outcome"], "refused");
        assert_eq!(report["phase"], "needs_review");
        assert_eq!(tree(&case.job(ID)), replacement);
        assert!(!case.journal(ID).join("data").exists());
        let conflict = load(&path);
        assert_journal_metadata(&case, ID, &conflict);
        assert_eq!(conflict["phase"], "needs_review");
        assert_eq!(conflict["reason"], "job_remove_identity_changed");
        assert_eq!(
            journal_invariants(&conflict),
            journal_invariants(&completed)
        );
        assert!(
            conflict["updated_at_unix_seconds"].as_u64().unwrap()
                >= completed["updated_at_unix_seconds"].as_u64().unwrap()
        );
    }
}

#[test]
fn explicit_apply_resumes_valid_prepared_or_retired_journal_and_refuses_identity_conflicts() {
    for mode in [
        "prepared",
        "prepared-blocked",
        "retired",
        "purging",
        "both",
        "wrong-identity",
    ] {
        let case = Case::new();
        let mut journal = staged_journal(
            &case,
            if mode.starts_with("prepared") {
                "prepared"
            } else if mode == "purging" {
                "purging"
            } else {
                "retired"
            },
        );
        if mode == "prepared-blocked" {
            put_attempt(&case, false);
        }
        if mode == "purging" {
            fs::remove_file(case.journal(ID).join("data/task.txt")).unwrap();
            journal["unlinked_objects"] = json!(1);
        }
        if mode == "both" {
            case.terminal(ID);
        }
        if mode == "wrong-identity" {
            journal["original_identity"]["inode"] = json!(
                journal["original_identity"]["inode"]
                    .as_u64()
                    .unwrap()
                    .checked_add(1)
                    .unwrap()
            );
        }
        assert_journal_metadata(&case, ID, &journal);
        save(&case.journal(ID).join("journal.json"), &journal);
        let source = tree(&case.job(ID));
        let retired = tree(&case.journal(ID).join("data"));
        if matches!(mode, "prepared-blocked" | "both" | "wrong-identity") {
            let report = case.removal(ID, true, 1);
            assert_eq!(report["outcome"], "refused");
            assert_eq!(tree(&case.job(ID)), source);
            assert_eq!(tree(&case.journal(ID).join("data")), retired);
            let after = load(&case.journal(ID).join("journal.json"));
            assert_journal_metadata(&case, ID, &after);
            assert_eq!(journal_invariants(&after), journal_invariants(&journal));
        } else {
            assert_eq!(case.removal(ID, true, 0)["outcome"], "removed");
            assert!(!case.job(ID).exists() && !case.journal(ID).join("data").exists());
            let after = load(&case.journal(ID).join("journal.json"));
            assert_journal_metadata(&case, ID, &after);
            assert_eq!(after["phase"], "removed");
            assert_eq!(
                after["unlinked_objects"],
                journal["original_counts"]["objects"]
            );
            for key in [
                "job_id",
                "operation_id",
                "original_identity",
                "original_counts",
                "created_at_unix_seconds",
            ] {
                assert_eq!(after[key], journal[key]);
            }
            assert_eq!(case.removal(ID, true, 0)["outcome"], "already_removed");
        }
    }
}

#[test]
fn partially_purged_retired_scope_refuses_every_endpoint_with_zero_or_one_record_left() {
    for records_left in ["none", "running-only", "result-only"] {
        for endpoint_kind in [
            "absent",
            "regular",
            "directory",
            "symlink",
            "socket",
            "fifo",
        ] {
            let case = Case::new();
            let mut journal = staged_journal(&case, "purging");
            let data = case.journal(ID).join("data");
            if records_left != "running-only" {
                fs::remove_file(data.join("running.json")).unwrap();
            }
            if records_left != "result-only" {
                fs::remove_file(data.join("result.json")).unwrap();
            }
            // Reserve a genuine object slot before inserting the endpoint. An
            // inventory-count excess must not mask the endpoint admission bug.
            fs::remove_file(data.join("task.txt")).unwrap();
            let outside = case.root().join("outside-marker");
            write(&outside, SECRET);
            let endpoint = data.join("control.sock");
            let mut listener = None;
            match endpoint_kind {
                "absent" => {}
                "regular" => write(&endpoint, b""),
                "directory" => private_dir(&endpoint),
                "symlink" => symlink(&outside, &endpoint).unwrap(),
                "socket" => listener = Some(socket(&endpoint)),
                "fifo" => fifo(&endpoint),
                _ => unreachable!(),
            }
            let before = tree(&data);
            let files = before
                .values()
                .filter(|n| n.mode & libc::S_IFMT == libc::S_IFREG)
                .count() as u64;
            let bytes: u64 = before
                .values()
                .filter(|n| n.mode & libc::S_IFMT == libc::S_IFREG)
                .map(|n| n.bytes.len() as u64)
                .sum();
            let remaining = before.len() as u64;
            let original = journal["original_counts"]["objects"].as_u64().unwrap();
            assert!(remaining <= original);
            assert!(files <= journal["original_counts"]["files"].as_u64().unwrap());
            assert!(
                bytes
                    <= journal["original_counts"]["logical_bytes"]
                        .as_u64()
                        .unwrap()
            );
            journal["unlinked_objects"] = json!(original - remaining);
            assert_journal_metadata(&case, ID, &journal);
            let path = case.journal(ID).join("journal.json");
            save(&path, &journal);
            let source = tree(&case.job(ID));
            let outside_before = tree(&outside);
            if endpoint_kind == "absent" {
                // Positive controls prove that all partially purged states are
                // valid recovery inputs, not merely other malformed refusals.
                eligible(&case.removal(ID, false, 0));
                assert_eq!(case.removal(ID, true, 0)["outcome"], "removed");
                assert!(!data.exists());
                let after = load(&path);
                assert_journal_metadata(&case, ID, &after);
                assert_eq!(after["phase"], "removed");
                assert_eq!(after["unlinked_objects"], original);
                for key in [
                    "job_id",
                    "operation_id",
                    "original_identity",
                    "original_counts",
                    "created_at_unix_seconds",
                ] {
                    assert_eq!(after[key], journal[key]);
                }
            } else {
                for apply in [false, true, true] {
                    let report = case.removal(ID, apply, 1);
                    assert!(matches!(
                        report["outcome"].as_str(),
                        Some("refused" | "partial")
                    ));
                    assert_eq!(report["eligible"], false);
                    assert_eq!(report["reason"], "job_remove_control_endpoint_present");
                    assert_eq!(
                        report["progress"]["unlinked_objects"],
                        journal["unlinked_objects"]
                    );
                    assert_eq!(tree(&case.job(ID)), source);
                    assert_eq!(
                        tree(&data),
                        before,
                        "endpoint refusal must not unlink even one more entry"
                    );
                    let after = load(&path);
                    assert_journal_metadata(&case, ID, &after);
                    assert_ne!(after["phase"], "removed");
                    assert_eq!(journal_invariants(&after), journal_invariants(&journal));
                }
            }
            assert_eq!(tree(&case.job(ID)), source);
            assert_eq!(tree(&outside), outside_before);
            drop(listener);
        }
    }
}

#[test]
fn inert_managed_wait_does_not_hold_history_fence_and_from_snapshot_survives_source_removal() {
    let case = Case::new();
    case.terminal(ID);
    case.backend();
    write(&case.root().join("hold"), b"hold inert workers");
    let mut owner = case.spawn(
        &mut case.run_job(&case.root().join("other-workspace"), None, true),
        true,
    );
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let ready = fs::read_dir(case.root())
            .unwrap()
            .filter(|e| {
                e.as_ref()
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .starts_with("backend-")
            })
            .count();
        if ready >= 2 {
            break;
        }
        assert!(
            owner.child.as_mut().unwrap().try_wait().unwrap().is_none(),
            "managed CLI exited before inert hold"
        );
        assert!(
            Instant::now() < deadline,
            "two inert contributors never reached hold"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    let start = Instant::now();
    assert_eq!(case.removal(ID, true, 0)["outcome"], "removed");
    assert!(
        start.elapsed() < Duration::from_secs(5),
        "history fence must not cover model wait"
    );
    assert!(owner.child.as_mut().unwrap().try_wait().unwrap().is_none());
    write(&case.root().join("release"), b"finish inert workers");
    let (status, out, err) = owner.finish();
    assert!(
        status.success(),
        "{} {}",
        String::from_utf8_lossy(&out),
        String::from_utf8_lossy(&err)
    );
    // A fresh plain run still works, and --from copies a bounded independent answer.
    let (status, out, _) = case.run(&mut case.run_job(&case.workspace(), None, false));
    assert!(status.success());
    let source: Value = serde_json::from_slice(&out).unwrap();
    let source_id = source["lineage"]["job_id"].as_str().unwrap();
    let (status, out, _) = case.run(&mut case.run_job(&case.workspace(), Some(source_id), false));
    assert!(status.success());
    let consumer: Value = serde_json::from_slice(&out).unwrap();
    let consumer_id = consumer["lineage"]["job_id"].as_str().unwrap();
    let snapshot = fs::read(case.job(consumer_id).join("context.answer.txt")).unwrap();
    assert!(!snapshot.is_empty());
    assert_eq!(case.removal(source_id, true, 0)["outcome"], "removed");
    assert_eq!(
        fs::read(case.job(consumer_id).join("context.answer.txt")).unwrap(),
        snapshot
    );
    let before = tree(&case.jobs());
    let (status, _, _) = case.run(&mut case.run_job(&case.workspace(), Some(source_id), false));
    assert_eq!(status.code(), Some(1));
    assert_eq!(
        tree(&case.jobs()),
        before,
        "missing --from source must fail before allocation"
    );
}
