//! Migration-aware removal acceptance, using only future case-private CLI calls.
//! Genuine seven-job batches come from `job migrate`, never copied user history.
//! No agents, Git, compiler, installed Coven, hooks, providers, or network.
#![cfg(target_os = "linux")]

use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    cell::Cell,
    collections::BTreeMap,
    ffi::CString,
    fs::{self, File, OpenOptions},
    os::{
        fd::AsRawFd,
        unix::{
            ffi::OsStrExt,
            fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt, symlink},
            process::CommandExt,
        },
    },
    path::{Path, PathBuf},
    process::{Child, Command, ExitStatus, Stdio},
    time::{Duration, Instant},
};

const IDS: [&str; 7] = [
    "job-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
    "job-bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
    "job-cccccccccccccccccccccccccccccccc",
    "job-dddddddddddddddddddddddddddddddd",
    "job-eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee",
    "job-ffffffffffffffffffffffffffffffff",
    "job-11111111111111111111111111111111",
];
const SELECTED: &str = IDS[0];
const ATTEMPT: &str = "attempt-22222222-2222-4222-8222-222222222222";
const SECRET: &[u8] = b"SYNTHETIC_MIGRATED_PRIVATE_ANSWER";

struct Case {
    temporary: Option<tempfile::TempDir>,
    serial: Cell<u64>,
}
impl Case {
    fn new() -> Self {
        let parent = PathBuf::from(
            std::env::var_os("TMPDIR")
                .expect("QA supplies disk-backed TMPDIR under agent-test-runs"),
        )
        .canonicalize()
        .unwrap();
        assert!(
            parent
                .components()
                .any(|p| p.as_os_str() == "agent-test-runs")
        );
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
        let case = Self {
            temporary: Some(
                tempfile::Builder::new()
                    .prefix("coven-removal-migration-")
                    .tempdir_in(parent)
                    .unwrap(),
            ),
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
            "tmp",
            "workspace",
        ] {
            private_dir(&case.root().join(name));
        }
        write(
            &case.root().join("fixture-owned"),
            b"case-private synthetic history",
        );
        write(&case.root().join("outside.keep"), SECRET);
        write(
            &case.workspace().join("source.keep"),
            b"user source sentinel, not a job artifact",
        );
        case
    }
    fn batch() -> Self {
        Self::batch_with_relations(false)
    }
    fn batch_with_relations(relations: bool) -> Self {
        let case = Self::new();
        case.seed_legacy(relations);
        let before = tree(&case.workspace());
        let preview = case.migrate(true, 0);
        assert_eq!(preview["counts"]["planned"], 7);
        assert_eq!(tree(&case.workspace()), before);
        assert!(!case.jobs().exists());
        let applied = case.migrate(false, 0);
        assert_eq!(applied["counts"]["migrated"], 7);
        assert_eq!(applied["applied"], true);
        let journals = case.migration_bytes();
        assert_eq!(
            journals.len(),
            1,
            "primary baseline must be one genuine engine-produced batch"
        );
        let document: Value = serde_json::from_slice(journals.values().next().unwrap()).unwrap();
        assert_eq!(document["contract"], "coven.job-migration-journal.v1");
        assert_eq!(document["workspace"], json!(case.workspace()));
        assert_eq!(document["root"], json!(case.jobs()));
        assert_eq!(document["entries"].as_array().unwrap().len(), 7);
        for id in IDS {
            let entry = document["entries"]
                .as_array()
                .unwrap()
                .iter()
                .find(|e| e["id"] == id)
                .unwrap();
            assert_eq!(entry["phase"], "aliased");
            assert_eq!(entry["src"], json!(case.alias(id)));
            assert_eq!(entry["dest"], json!(case.job(id)));
            let meta = fs::metadata(case.job(id)).unwrap();
            assert_eq!(entry["identity"]["dev"], meta.dev());
            assert_eq!(entry["identity"]["ino"], meta.ino());
            assert_eq!(fs::read_link(case.alias(id)).unwrap(), case.job(id));
        }
        case
    }
    fn root(&self) -> &Path {
        self.temporary.as_ref().unwrap().path()
    }
    fn workspace(&self) -> PathBuf {
        self.root().join("workspace")
    }
    fn legacy(&self) -> PathBuf {
        self.workspace().join(".coven/jobs")
    }
    fn alias(&self, id: &str) -> PathBuf {
        self.legacy().join(id)
    }
    fn jobs(&self) -> PathBuf {
        self.root().join("data/coven/jobs")
    }
    fn job(&self, id: &str) -> PathBuf {
        self.jobs().join(id)
    }
    fn journal(&self, id: &str) -> PathBuf {
        self.jobs().join(".removals").join(id).join("journal.json")
    }
    fn data(&self, id: &str) -> PathBuf {
        self.jobs().join(".removals").join(id).join("data")
    }
    fn seed_legacy(&self, relations: bool) {
        private_dir(&self.legacy());
        write(&self.legacy().join(".migration.lock"), b"");
        for id in IDS {
            let directory = self.alias(id);
            private_dir(&directory);
            let mut record = terminal_record(&self.workspace(), &directory);
            if relations && [SELECTED, IDS[1]].contains(&id) {
                record["lineage"] = json!({"version":1,"basis":"unauthenticated","job_id":id,
                    "root_job_id":SELECTED,"parent_job_id":if id == SELECTED {None} else {Some(SELECTED)},
                    "depth":if id == SELECTED {0} else {1},"association":if id == SELECTED {"root"} else {"inherited"}});
            }
            if relations && id == IDS[1] {
                record["input_context"] = json!({"contract":"coven.job-input-context.v1","source_job_id":SELECTED,
                    "source_kind":"leaf","source_recorded_status":"process_succeeded","source_partial":false,
                    "source_answer_bytes":SECRET.len(),"source_answer_sha256":format!("{:x}", Sha256::digest(SECRET)),
                    "new_task_bytes":4,"new_task_sha256":"a".repeat(64),"effective_prompt_bytes":128,
                    "effective_prompt_sha256":"b".repeat(64),"trust":"untrusted_saved_answer","relation":"context_input_not_execution_parent"});
                write(&directory.join("context.answer.txt"), SECRET);
            }
            save_records(&directory, &record);
            write(&directory.join("answer.txt"), SECRET);
            write(&directory.join("prompt.txt"), SECRET);
        }
    }
    fn run(&self, args: &[&str], workspace: Option<&Path>) -> (ExitStatus, Vec<u8>, Vec<u8>) {
        let serial = self.serial.get();
        self.serial.set(serial + 1);
        let out = self.root().join(format!("operator-{serial}.out"));
        let err = self.root().join(format!("operator-{serial}.err"));
        let mut command = Command::new(env!("CARGO_BIN_EXE_coven"));
        command.args(args);
        if let Some(workspace) = workspace {
            command.arg(workspace);
        }
        command
            .env_clear()
            .env("HOME", self.root().join("home"))
            .env("XDG_DATA_HOME", self.root().join("data"))
            .env("XDG_STATE_HOME", self.root().join("state"))
            .env("XDG_CONFIG_HOME", self.root().join("config"))
            .env("XDG_CACHE_HOME", self.root().join("cache"))
            .env("XDG_RUNTIME_DIR", self.root().join("runtime"))
            .env("TMPDIR", self.root().join("tmp"))
            .env("PATH", self.root().join("bin"))
            .env("LANG", "C.UTF-8")
            .env("RUSTUP_AUTO_INSTALL", "0")
            .current_dir(self.root())
            .stdin(Stdio::null())
            .stdout(capture(&out))
            .stderr(capture(&err))
            .process_group(0);
        let mut child = OwnedChild {
            child: None,
            out,
            err,
            done: false,
        };
        child.child = Some(command.spawn().unwrap());
        child.finish()
    }
    fn json(&self, args: &[&str], workspace: Option<&Path>, exit: i32) -> Value {
        let (status, out, err) = self.run(args, workspace);
        assert_eq!(
            status.code(),
            Some(exit),
            "out={} err={}",
            String::from_utf8_lossy(&out),
            String::from_utf8_lossy(&err)
        );
        serde_json::from_slice(&out)
            .expect("expected retained JSON, including eligibility refusals")
    }
    fn remove(&self, id: &str, dry_run: bool, exit: i32) -> Value {
        let before = dry_run.then(|| self.history());
        let args = if dry_run {
            vec!["job", "remove", id, "--dry-run", "--json"]
        } else {
            vec!["job", "remove", id, "--json"]
        };
        let report = self.json(&args, None, exit);
        assert_eq!(report["contract"], "coven.job-removal.v1");
        assert_eq!(report["job_id"], id);
        assert_eq!(report["apply"], !dry_run);
        assert_eq!(report["cli_exit_code"], exit);
        assert!(
            !serde_json::to_vec(&report)
                .unwrap()
                .windows(SECRET.len())
                .any(|p| p == SECRET)
        );
        if let Some(before) = before {
            assert_eq!(
                self.history(),
                before,
                "preview must not create a store/lock/journal or change any alias"
            );
        }
        report
    }
    fn migrate(&self, dry_run: bool, exit: i32) -> Value {
        let before = dry_run.then(|| self.history());
        let args = if dry_run {
            vec!["job", "migrate", "--json", "--dry-run"]
        } else {
            vec!["job", "migrate", "--json"]
        };
        let report = self.json(&args, Some(&self.workspace()), exit);
        assert_eq!(report["contract"], "coven.job-migration.v1");
        assert_eq!(report["workspace"], json!(self.workspace()));
        assert_eq!(report["root"], json!(self.jobs()));
        assert_eq!(report["dry_run"], dry_run);
        assert_eq!(report["inspection"]["suggested_exit_code"], exit);
        if let Some(before) = before {
            assert_eq!(self.history(), before);
        }
        report
    }
    fn history(&self) -> (Tree, Tree) {
        (tree(&self.root().join("data")), tree(&self.workspace()))
    }
    fn migration_path(&self) -> PathBuf {
        let files = self.migration_bytes();
        assert_eq!(files.len(), 1);
        files.keys().next().unwrap().clone()
    }
    fn migration_bytes(&self) -> BTreeMap<PathBuf, Vec<u8>> {
        let directory = self.jobs().join(".migrations");
        if !directory.exists() {
            return BTreeMap::new();
        }
        fs::read_dir(directory)
            .unwrap()
            .map(|e| {
                let path = e.unwrap().path();
                let bytes = fs::read(&path).unwrap();
                (path, bytes)
            })
            .collect()
    }
    fn preserved(&self) -> BTreeMap<PathBuf, Tree> {
        let mut paths = IDS[1..].iter().map(|id| self.job(id)).collect::<Vec<_>>();
        paths.extend(IDS[1..].iter().map(|id| self.alias(id)));
        paths.extend([
            self.root().join("outside.keep"),
            self.workspace().join("source.keep"),
            self.jobs().join(".store.lock"),
            self.legacy().join(".store.lock"),
            self.legacy().join(".migration.lock"),
        ]);
        paths
            .into_iter()
            .map(|path| {
                let contents = tree(&path);
                (path, contents)
            })
            .collect()
    }
    fn unchanged(
        &self,
        preserved: &BTreeMap<PathBuf, Tree>,
        journals: &BTreeMap<PathBuf, Vec<u8>>,
    ) {
        for (path, before) in preserved {
            assert_eq!(
                tree(path),
                *before,
                "unrelated private entry changed: {}",
                path.display()
            );
        }
        assert_eq!(
            self.migration_bytes(),
            *journals,
            "migration documents are immutable removal evidence"
        );
    }
    fn refusal_before_retirement(&self) {
        let before = self.history();
        for dry_run in [true, false] {
            let report = self.remove(SELECTED, dry_run, 1);
            assert_eq!(report["outcome"], "refused");
            assert_eq!(report["eligible"], false);
            assert!(!report["refusal_reasons"].as_array().unwrap().is_empty());
            assert_eq!(self.history(), before);
            assert!(self.job(SELECTED).is_dir());
            assert!(!self.data(SELECTED).exists());
        }
    }
}
impl Drop for Case {
    fn drop(&mut self) {
        if let Err(error) = self.temporary.take().unwrap().close() {
            if std::thread::panicking() {
                eprintln!("migration-removal fixture cleanup failed: {error}");
            } else {
                panic!("migration-removal fixture cleanup failed: {error}");
            }
        }
    }
}
struct OwnedChild {
    child: Option<Child>,
    out: PathBuf,
    err: PathBuf,
    done: bool,
}
impl OwnedChild {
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
            assert!(Instant::now() < end, "private operator exceeded 30 seconds");
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}
impl Drop for OwnedChild {
    fn drop(&mut self) {
        let Some(child) = self.child.as_mut() else {
            return;
        };
        if self.done || matches!(child.try_wait(), Ok(Some(_))) {
            return;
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
            "could not confirm reaping owned migration operator PID {}",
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
}
fn write(path: &Path, bytes: &[u8]) {
    fs::write(path, bytes).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
}
fn capture(path: &Path) -> File {
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .unwrap()
}
fn save(path: &Path, value: &Value) {
    write(path, &serde_json::to_vec_pretty(value).unwrap());
}
fn load(path: &Path) -> Value {
    serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
}
fn terminal_record(workspace: &Path, directory: &Path) -> Value {
    json!({"schema_version":1,"agent":"opencode","adapter":"opencode-ndjson-v1","status":"process_succeeded",
        "execute":true,"dry_run":false,"workspace":workspace,"cwd":workspace,"job_directory":directory,
        "created_at_unix_seconds":1,"started_at_unix_seconds":1,"finished_at_unix_seconds":2,"task_verification":"not_performed",
        "process":{"outcome":"exited","exit_code":0,"process_succeeded":true,"child_reaped":true,"local_group_absent":true},
        "protocol":{"valid":true},"output":{"complete":true},
        "answer":{"available":true,"bytes":SECRET.len(),"partial":false,"truncated":false},
        "server_cleanup_confirmed":false,"remote_cancellation_confirmed":false,"warnings":[],"cli_exit_code":0})
}
fn save_records(directory: &Path, record: &Value) {
    let mut initial = record.clone();
    initial["status"] = json!("running");
    initial
        .as_object_mut()
        .unwrap()
        .remove("finished_at_unix_seconds");
    save(&directory.join("running.json"), &initial);
    save(&directory.join("result.json"), record);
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
type Tree = BTreeMap<PathBuf, Node>;
fn tree(root: &Path) -> Tree {
    fn visit(root: &Path, at: &Path, rows: &mut Tree) {
        let m = fs::symlink_metadata(at).unwrap();
        let bytes = if m.is_file() {
            fs::read(at).unwrap()
        } else if m.file_type().is_symlink() {
            fs::read_link(at).unwrap().as_os_str().as_bytes().to_vec()
        } else {
            Vec::new()
        };
        rows.insert(
            at.strip_prefix(root).unwrap().to_owned(),
            Node {
                dev: m.dev(),
                ino: m.ino(),
                mode: m.mode(),
                uid: m.uid(),
                modified: (m.mtime(), m.mtime_nsec()),
                changed: (m.ctime(), m.ctime_nsec()),
                bytes,
            },
        );
        if m.is_dir() {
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
fn eligible(report: &Value) {
    assert_eq!(report["outcome"], "preview");
    assert_eq!(report["eligible"], true);
    assert_eq!(report["coverage"]["complete"], true);
}
fn removal_metadata(case: &Case, journal: &Value) {
    assert_eq!(journal["contract"], "coven.job-removal-journal.v1");
    assert_eq!(journal["version"], 1);
    assert_eq!(journal["job_id"], SELECTED);
    for key in journal.as_object().unwrap().keys() {
        assert!(matches!(
            key.as_str(),
            "contract"
                | "version"
                | "job_id"
                | "operation_id"
                | "original_identity"
                | "phase"
                | "original_counts"
                | "unlinked_objects"
                | "reason"
                | "created_at_unix_seconds"
                | "updated_at_unix_seconds"
                | "migration_aliases"
        ));
    }
    for guard in journal["migration_aliases"]
        .as_array()
        .expect("migration removal needs durable scope guards")
    {
        for key in guard.as_object().unwrap().keys() {
            assert!(matches!(
                key.as_str(),
                "scope_digest"
                    | "ancestry_digest"
                    | "missing_components"
                    | "state"
                    | "entry_identity"
            ));
        }
        for key in ["scope_digest", "ancestry_digest"] {
            let hash = guard[key].as_str().unwrap();
            assert_eq!(hash.len(), 64);
            assert!(
                hash.bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            );
        }
        assert!(matches!(
            guard["state"].as_str(),
            Some("pending" | "absent" | "unlinked")
        ));
        let missing = guard["missing_components"].as_u64().unwrap();
        assert!(missing <= 129);
        if guard["state"] == "pending" {
            assert_eq!(missing, 0);
            assert_eq!(guard["entry_identity"].as_object().unwrap().len(), 2);
            for key in ["device", "inode"] {
                assert!(guard["entry_identity"][key].as_u64().is_some());
            }
        } else {
            assert!(missing > 0);
            assert!(guard.get("entry_identity").is_none());
        }
    }
    let bytes = serde_json::to_vec(journal).unwrap();
    for forbidden in [
        SECRET,
        case.root().as_os_str().as_bytes(),
        b"answer.txt",
        b"prompt.txt",
        b".coven",
        b"control.sock",
    ] {
        assert!(!bytes.windows(forbidden.len()).any(|p| p == forbidden));
    }
}
fn intentionally(report: &Value, id: &str, status: &str) {
    let entry = report["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["id"] == id)
        .unwrap();
    assert_eq!(entry["status"], status);
    assert!(report["counts"][status].as_u64().unwrap() >= 1);
}

fn scope_digest(case: &Case, id: &str, identity: &Value) -> String {
    // Independent serialization of migration.rs AliasScope declaration order.
    #[derive(serde::Serialize)]
    struct Scope<'a> {
        contract: &'static str,
        workspace: &'a Path,
        legacy_root: &'a Path,
        alias_name: &'a str,
        expected_target: &'a Path,
        original_device: u64,
        original_inode: u64,
    }
    let bytes = serde_json::to_vec(&Scope {
        contract: "coven.job-removal-migration-scope.v1",
        workspace: &case.workspace(),
        legacy_root: &case.legacy(),
        alias_name: id,
        expected_target: &case.job(id),
        original_device: identity["device"].as_u64().unwrap(),
        original_inode: identity["inode"].as_u64().unwrap(),
    })
    .unwrap();
    format!("{:x}", Sha256::digest(bytes))
}

fn stage_recovery(case: &Case, window: &str) -> Value {
    if window == "scope-absent" {
        fs::remove_dir_all(case.legacy()).unwrap();
    }
    // Actual removal of another job in this same batch provides the schema and
    // current ancestor digest. Every alias has exactly the same ancestor chain;
    // we claim nothing about its identity at historical migration time.
    let seed = IDS[6];
    assert_eq!(case.remove(seed, false, 0)["outcome"], "removed");
    let mut journal = load(&case.journal(seed));
    assert_eq!(journal["migration_aliases"].as_array().unwrap().len(), 1);
    assert_eq!(
        journal["migration_aliases"][0]["scope_digest"],
        scope_digest(case, seed, &journal["original_identity"])
    );
    let selected = fs::metadata(case.job(SELECTED)).unwrap();
    let preview = case.remove(SELECTED, true, 0);
    eligible(&preview);
    journal["job_id"] = json!(SELECTED);
    let mut operation = journal["operation_id"].as_str().unwrap().to_owned();
    let last = operation.pop().unwrap();
    operation.push(if last == 'a' { 'b' } else { 'a' });
    journal["operation_id"] = json!(operation);
    journal["original_identity"] = json!({"device":selected.dev(),"inode":selected.ino()});
    journal["original_counts"] = json!({"objects":preview["selected"]["objects"],
        "files":preview["selected"]["files"],"logical_bytes":preview["selected"]["logical_bytes"]});
    journal["unlinked_objects"] = json!(0);
    journal["reason"] = Value::Null;
    journal["phase"] = json!(if window == "prepared" {
        "prepared"
    } else if window == "purging" {
        "purging"
    } else {
        "retired"
    });
    let digest = scope_digest(case, SELECTED, &journal["original_identity"]);
    let guard = &mut journal["migration_aliases"][0];
    guard["scope_digest"] = json!(digest);
    if window != "scope-absent" {
        let alias = fs::symlink_metadata(case.alias(SELECTED)).unwrap();
        guard["state"] = json!("pending");
        guard["missing_components"] = json!(0);
        guard["entry_identity"] = json!({"device":alias.dev(),"inode":alias.ino()});
        if window == "purging" {
            fs::remove_file(case.alias(SELECTED)).unwrap();
            guard["state"] = json!("unlinked");
            guard["missing_components"] = json!(1);
            guard.as_object_mut().unwrap().remove("entry_identity");
        }
        if window == "unlink-before-publication" {
            fs::remove_file(case.alias(SELECTED)).unwrap();
        }
    }
    private_dir(case.journal(SELECTED).parent().unwrap());
    if window != "prepared" {
        fs::rename(case.job(SELECTED), case.data(SELECTED)).unwrap();
    }
    if window == "purging" {
        fs::remove_file(case.data(SELECTED).join("prompt.txt")).unwrap();
        journal["unlinked_objects"] = json!(1);
    }
    removal_metadata(case, &journal);
    save(&case.journal(SELECTED), &journal);
    journal
}

fn immutable_journal(value: &Value) -> Value {
    let mut value = value.clone();
    for key in [
        "phase",
        "reason",
        "updated_at_unix_seconds",
        "migration_aliases",
    ] {
        value.as_object_mut().unwrap().remove(key);
    }
    value
}

#[test]
fn genuine_seven_job_preview_then_remove_one_preserves_six_aliases_snapshots_and_attempt_refs() {
    let case = Case::batch_with_relations(true);
    let directory = case.root().join("data/coven/attempts").join(ATTEMPT);
    private_dir(&directory);
    let mut attempt = json!({"contract":"coven.attempt.v1","schema_version":1,"attempt_id":ATTEMPT,
        "operation_id":ATTEMPT.strip_prefix("attempt-").unwrap(),"source_directory":case.root().join("unopened-source"),
        "source_common_directory":case.root().join("unopened-source/.git"),"target_directory":case.workspace(),
        "base_commit":"a".repeat(40),"branch":"attempt/migrated-history","approved_plan_sha256":"b".repeat(64),
        "task":{"bytes":4,"sha256":"c".repeat(64)},"backend_preflight":{},"created_at_unix_seconds":1,
        "execute":true,"dry_run":false,"limits":{"timeout_seconds":20,"max_output_bytes":4096},"status":"preparing","reason":null,
        "attachment_policy":"ygg_configured_at_apply","task_verification":"not_performed",
        "control":{"contract":"coven.attempt-control.v1","attempt_id":ATTEMPT,"instance_id":"d".repeat(32),"endpoint":"control.sock"},
        "provisioning":{"outcome":"succeeded"},"workflow_job":{"job_id":SELECTED,"eligible":true}});
    save(&directory.join("running.json"), &attempt);
    attempt["status"] = json!("completed");
    attempt["finished_at_unix_seconds"] = json!(2);
    attempt["cli_exit_code"] = json!(0);
    attempt["answer"] = json!({"available":true,"bytes":4,"partial":false,"truncated":false});
    save(&directory.join("result.json"), &attempt);
    let attempts = tree(&directory);
    let preserved = case.preserved();
    let journals = case.migration_bytes();
    let preview = case.remove(SELECTED, true, 0);
    eligible(&preview);
    assert_eq!(preview["migration"]["aliases_unlinked"], 0);
    assert_eq!(preview["migration"]["referenced"], true);
    assert_eq!(preview["migration"]["aliases"].as_array().unwrap().len(), 1);
    assert_eq!(
        preview["migration"]["aliases"][0]["location"],
        json!(case.alias(SELECTED))
    );
    assert_eq!(preview["migration"]["aliases"][0]["status"], "pending");
    for (key, id) in [
        ("child_ids", IDS[1]),
        ("context_consumer_ids", IDS[1]),
        ("attempt_ids", ATTEMPT),
    ] {
        assert!(
            preview["relations"][key]
                .as_array()
                .unwrap()
                .iter()
                .any(|v| v == id)
        );
    }
    let removed = case.remove(SELECTED, false, 0);
    assert_eq!(removed["outcome"], "removed");
    assert_eq!(removed["migration"]["aliases_unlinked"], 1);
    assert_eq!(
        removed["progress"]["unlinked_objects"], preview["selected"]["objects"],
        "alias count must not inflate job-tree progress"
    );
    assert!(fs::symlink_metadata(case.alias(SELECTED)).is_err());
    assert!(!case.job(SELECTED).exists());
    let journal = load(&case.journal(SELECTED));
    removal_metadata(&case, &journal);
    assert_eq!(journal["migration_aliases"].as_array().unwrap().len(), 1);
    assert_eq!(journal["migration_aliases"][0]["state"], "unlinked");
    case.unchanged(&preserved, &journals);
    assert_eq!(tree(&directory), attempts);
    assert_eq!(
        fs::read(case.job(IDS[1]).join("context.answer.txt")).unwrap(),
        SECRET
    );
}

#[test]
fn already_absent_alias_or_legacy_components_are_allowed_without_recreation() {
    for missing in ["leaf", "jobs", "coven", "workspace"] {
        let case = Case::batch();
        match missing {
            "leaf" => fs::remove_file(case.alias(SELECTED)).unwrap(),
            "jobs" => fs::remove_dir_all(case.legacy()).unwrap(),
            "coven" => fs::remove_dir_all(case.workspace().join(".coven")).unwrap(),
            "workspace" => fs::remove_dir_all(case.workspace()).unwrap(),
            _ => unreachable!(),
        }
        let preserved = case.preserved();
        let journals = case.migration_bytes();
        eligible(&case.remove(SELECTED, true, 0));
        let removed = case.remove(SELECTED, false, 0);
        assert_eq!(removed["outcome"], "removed");
        assert_eq!(removed["migration"]["aliases_unlinked"], 0);
        assert!(fs::symlink_metadata(case.alias(SELECTED)).is_err());
        removal_metadata(&case, &load(&case.journal(SELECTED)));
        case.unchanged(&preserved, &journals);
        match missing {
            "jobs" => assert!(!case.legacy().exists()),
            "coven" => assert!(!case.workspace().join(".coven").exists()),
            "workspace" => assert!(!case.workspace().exists()),
            _ => {}
        }
    }
}

#[test]
fn tampered_alias_leaf_refuses_before_retirement_and_never_follows_target() {
    for kind in [
        "regular",
        "directory",
        "wrong-target",
        "relative-target",
        "dangling-wrong-target",
    ] {
        let case = Case::batch();
        fs::remove_file(case.alias(SELECTED)).unwrap();
        match kind {
            "regular" => write(&case.alias(SELECTED), SECRET),
            "directory" => private_dir(&case.alias(SELECTED)),
            "wrong-target" => {
                symlink(case.root().join("outside.keep"), case.alias(SELECTED)).unwrap()
            }
            "relative-target" => symlink(
                case.job(SELECTED).strip_prefix("/").unwrap(),
                case.alias(SELECTED),
            )
            .unwrap(),
            "dangling-wrong-target" => {
                symlink(case.root().join("nonexistent"), case.alias(SELECTED)).unwrap()
            }
            _ => unreachable!(),
        }
        let outside = tree(&case.root().join("outside.keep"));
        case.refusal_before_retirement();
        assert_eq!(tree(&case.root().join("outside.keep")), outside);
    }
}

#[test]
fn symlinked_or_wrong_type_legacy_ancestor_refuses_without_traversal() {
    for ancestor in ["jobs", "coven", "workspace"] {
        for replacement in ["symlink", "regular"] {
            let case = Case::batch();
            let path = match ancestor {
                "jobs" => case.legacy(),
                "coven" => case.workspace().join(".coven"),
                _ => case.workspace(),
            };
            let parked = case.root().join("parked-ancestor");
            fs::rename(&path, &parked).unwrap();
            if replacement == "symlink" {
                symlink(&parked, &path).unwrap();
            } else {
                write(&path, SECRET);
            }
            let before = tree(&parked);
            case.refusal_before_retirement();
            assert_eq!(tree(&parked), before);
        }
    }
}

#[test]
fn incomplete_malformed_foreign_or_wrong_node_migration_evidence_refuses() {
    for mode in [
        "partial-selected",
        "partial-other",
        "unknown-phase",
        "unknown-entry",
        "malformed",
        "foreign-namespace",
        "wrong-inode",
        "replacement-node",
    ] {
        let case = Case::batch();
        let path = case.migration_path();
        let mut doc = load(&path);
        let selected = doc["entries"]
            .as_array()
            .unwrap()
            .iter()
            .position(|e| e["id"] == SELECTED)
            .unwrap();
        match mode {
            "partial-selected" => doc["entries"][selected]["phase"] = json!("moved"),
            "partial-other" => {
                let i = (selected + 1) % 7;
                doc["entries"][i]["phase"] = json!("planned");
            }
            "unknown-phase" => doc["entries"][selected]["phase"] = json!("invented"),
            "unknown-entry" => save(&case.jobs().join(".migrations/unexpected.json"), &doc),
            "malformed" => {}
            "foreign-namespace" => {
                doc["root"] = json!(case.root().join("foreign/coven/jobs"));
                for entry in doc["entries"].as_array_mut().unwrap() {
                    entry["dest"] = json!(
                        case.root()
                            .join("foreign/coven/jobs")
                            .join(entry["id"].as_str().unwrap())
                    );
                }
            }
            "wrong-inode" => {
                doc["entries"][selected]["identity"]["ino"] = json!(
                    doc["entries"][selected]["identity"]["ino"]
                        .as_u64()
                        .unwrap()
                        .checked_add(1)
                        .unwrap()
                )
            }
            "replacement-node" => {
                let parked = case.root().join("original-job");
                fs::rename(case.job(SELECTED), &parked).unwrap();
                restore_regular_tree(&parked, &case.job(SELECTED));
                assert_ne!(
                    fs::metadata(&parked).unwrap().ino(),
                    fs::metadata(case.job(SELECTED)).unwrap().ino()
                );
            }
            _ => unreachable!(),
        }
        if mode == "malformed" {
            write(&path, b"{broken");
        } else {
            save(&path, &doc);
        }
        case.refusal_before_retirement();
    }
}

fn restore_regular_tree(from: &Path, to: &Path) {
    // Fixture trees contain only owned regular files/directories; no aliases.
    private_dir(to);
    for entry in fs::read_dir(from).unwrap() {
        let path = entry.unwrap().path();
        let metadata = fs::symlink_metadata(&path).unwrap();
        let dest = to.join(path.file_name().unwrap());
        if metadata.is_dir() {
            restore_regular_tree(&path, &dest);
        } else {
            assert!(metadata.is_file());
            write(&dest, &fs::read(path).unwrap());
        }
    }
}

#[test]
fn duplicate_consistent_migration_references_unlink_once_but_conflicts_refuse() {
    for conflict in [false, true] {
        let case = Case::batch();
        let mut duplicate = load(&case.migration_path());
        if conflict {
            let entry = duplicate["entries"]
                .as_array_mut()
                .unwrap()
                .iter_mut()
                .find(|e| e["id"] == SELECTED)
                .unwrap();
            entry["identity"]["ino"] = json!(
                entry["identity"]["ino"]
                    .as_u64()
                    .unwrap()
                    .checked_add(1)
                    .unwrap()
            );
        }
        save(
            &case.jobs().join(".migrations/batch-duplicate.json"),
            &duplicate,
        );
        if conflict {
            case.refusal_before_retirement();
        } else {
            let preserved = case.preserved();
            let docs = case.migration_bytes();
            eligible(&case.remove(SELECTED, true, 0));
            let removed = case.remove(SELECTED, false, 0);
            assert_eq!(removed["outcome"], "removed");
            assert_eq!(removed["migration"]["aliases_unlinked"], 1);
            case.unchanged(&preserved, &docs);
            assert_eq!(
                load(&case.journal(SELECTED))["migration_aliases"]
                    .as_array()
                    .unwrap()
                    .len(),
                1
            );
        }
    }
}

#[test]
fn producer_derived_prepared_retired_dangling_and_unpublished_alias_windows_resume_safely() {
    for window in [
        "prepared",
        "retired",
        "unlink-before-publication",
        "purging",
    ] {
        let case = Case::batch();
        let journal = stage_recovery(&case, window);
        let preserved = case.preserved();
        let docs = case.migration_bytes();
        if window == "retired" {
            // Raw literal equality is the only target qualification: the target
            // is now dangling because central data has already been retired.
            assert_eq!(
                fs::read_link(case.alias(SELECTED)).unwrap(),
                case.job(SELECTED)
            );
            assert!(!case.alias(SELECTED).exists());
            assert!(fs::symlink_metadata(case.alias(SELECTED)).is_ok());
        }
        if window == "unlink-before-publication" || window == "purging" {
            for dry_run in [true, false] {
                let before = case.history();
                let migration = case.migrate(dry_run, 0);
                intentionally(&migration, SELECTED, "intentionally_retired");
                assert_eq!(
                    case.history(),
                    before,
                    "migration must not recover aliases owned by a retirement transaction"
                );
                assert!(case.data(SELECTED).is_dir());
            }
        }
        let before = case.history();
        eligible(&case.remove(SELECTED, true, 0));
        assert_eq!(case.history(), before);
        let removed = case.remove(SELECTED, false, 0);
        assert_eq!(removed["outcome"], "removed");
        assert_eq!(
            removed["migration"]["aliases_unlinked"],
            if window == "prepared" || window == "retired" {
                1
            } else {
                0
            }
        );
        assert!(!case.job(SELECTED).exists() && !case.data(SELECTED).exists());
        assert!(fs::symlink_metadata(case.alias(SELECTED)).is_err());
        let completed = load(&case.journal(SELECTED));
        removal_metadata(&case, &completed);
        assert_eq!(completed["phase"], "removed");
        assert_eq!(
            completed["unlinked_objects"],
            journal["original_counts"]["objects"]
        );
        for key in [
            "operation_id",
            "original_identity",
            "original_counts",
            "created_at_unix_seconds",
        ] {
            assert_eq!(completed[key], journal[key]);
        }
        if window == "unlink-before-publication" {
            assert_eq!(completed["migration_aliases"][0]["state"], "absent");
        }
        case.unchanged(&preserved, &docs);
        assert_eq!(
            case.remove(SELECTED, false, 0)["outcome"],
            "already_removed"
        );
    }
}

#[test]
fn resume_rejects_changed_ancestors_replaced_pending_aliases_and_reappearing_scopes() {
    for mode in [
        "parent-replaced",
        "pending-entry-replaced",
        "unlinked-reappears",
        "absent-reappears",
        "missing-root-reappears",
        "batch-changed",
    ] {
        let case = Case::batch();
        let window = match mode {
            "unlinked-reappears" | "absent-reappears" => "purging",
            "missing-root-reappears" => "scope-absent",
            _ => "retired",
        };
        let mut journal = stage_recovery(&case, window);
        match mode {
            "parent-replaced" => {
                let parked = case.root().join("pinned-old-legacy");
                fs::rename(case.legacy(), &parked).unwrap();
                private_dir(&case.legacy());
                // Preserve every entry inode, including the selected alias, so
                // the changed parent identity alone must stop resume.
                for entry in fs::read_dir(&parked).unwrap() {
                    let path = entry.unwrap().path();
                    fs::rename(&path, case.legacy().join(path.file_name().unwrap())).unwrap();
                }
            }
            "pending-entry-replaced" => {
                fs::rename(case.alias(SELECTED), case.root().join("pinned-old-alias")).unwrap();
                symlink(case.job(SELECTED), case.alias(SELECTED)).unwrap();
            }
            "absent-reappears" => {
                journal["migration_aliases"][0]["state"] = json!("absent");
                save(&case.journal(SELECTED), &journal);
                symlink(case.job(SELECTED), case.alias(SELECTED)).unwrap();
            }
            "unlinked-reappears" => symlink(case.job(SELECTED), case.alias(SELECTED)).unwrap(),
            "missing-root-reappears" => {
                private_dir(&case.legacy());
                symlink(case.job(SELECTED), case.alias(SELECTED)).unwrap();
            }
            "batch-changed" => {
                let path = case.migration_path();
                let mut doc = load(&path);
                let entry = doc["entries"]
                    .as_array_mut()
                    .unwrap()
                    .iter_mut()
                    .find(|e| e["id"] == IDS[1])
                    .unwrap();
                entry["phase"] = json!("moved");
                save(&path, &doc);
            }
            _ => unreachable!(),
        }
        let source = tree(&case.job(SELECTED));
        let data = tree(&case.data(SELECTED));
        let alias = tree(&case.alias(SELECTED));
        let preserved = case.preserved();
        let docs = case.migration_bytes();
        for dry_run in [true, false, false] {
            let report = case.remove(SELECTED, dry_run, 1);
            assert!(matches!(
                report["outcome"].as_str(),
                Some("partial" | "refused")
            ));
            assert_eq!(report["eligible"], false);
            assert_eq!(tree(&case.job(SELECTED)), source);
            assert_eq!(tree(&case.data(SELECTED)), data);
            assert_eq!(tree(&case.alias(SELECTED)), alias);
            let after = load(&case.journal(SELECTED));
            removal_metadata(&case, &after);
            assert_ne!(after["phase"], "removed");
            assert_eq!(immutable_journal(&after), immutable_journal(&journal));
            case.unchanged(&preserved, &docs);
        }
    }
}

#[test]
fn completed_removal_rechecks_alias_absence_and_never_unlinks_a_reappearance() {
    for target in ["original", "outside"] {
        let case = Case::batch();
        assert_eq!(case.remove(SELECTED, false, 0)["outcome"], "removed");
        let completed = load(&case.journal(SELECTED));
        removal_metadata(&case, &completed);
        assert_eq!(
            case.remove(SELECTED, false, 0)["outcome"],
            "already_removed"
        );
        symlink(
            if target == "original" {
                case.job(SELECTED)
            } else {
                case.root().join("outside.keep")
            },
            case.alias(SELECTED),
        )
        .unwrap();
        let leaf = tree(&case.alias(SELECTED));
        let preserved = case.preserved();
        let docs = case.migration_bytes();
        for dry_run in [true, false, false] {
            let report = case.remove(SELECTED, dry_run, 1);
            assert!(matches!(
                report["outcome"].as_str(),
                Some("refused" | "partial")
            ));
            assert!(!case.job(SELECTED).exists() && !case.data(SELECTED).exists());
            assert_eq!(tree(&case.alias(SELECTED)), leaf);
            let journal = load(&case.journal(SELECTED));
            removal_metadata(&case, &journal);
            assert_eq!(journal["original_identity"], completed["original_identity"]);
            assert_eq!(journal["operation_id"], completed["operation_id"]);
            assert_eq!(journal["unlinked_objects"], completed["unlinked_objects"]);
        }
        case.unchanged(&preserved, &docs);
    }
}

#[test]
fn migration_after_removal_reports_intentional_history_and_repairs_only_unrelated_alias() {
    let case = Case::batch();
    assert_eq!(case.remove(SELECTED, false, 0)["outcome"], "removed");
    fs::remove_file(case.alias(IDS[1])).unwrap();
    let other_jobs = IDS[1..]
        .iter()
        .map(|id| (case.job(id), tree(&case.job(id))))
        .collect::<Vec<_>>();
    let docs = case.migration_bytes();
    let tombstone = tree(case.journal(SELECTED).parent().unwrap());
    let preview = case.migrate(true, 0);
    intentionally(&preview, SELECTED, "intentionally_removed");
    assert_eq!(preview["counts"]["planned"], 1);
    let applied = case.migrate(false, 0);
    intentionally(&applied, SELECTED, "intentionally_removed");
    assert_eq!(applied["counts"]["migrated"], 1);
    assert_eq!(fs::read_link(case.alias(IDS[1])).unwrap(), case.job(IDS[1]));
    assert!(fs::symlink_metadata(case.alias(SELECTED)).is_err());
    assert!(!case.job(SELECTED).exists());
    assert_eq!(case.migration_bytes(), docs);
    assert_eq!(tree(case.journal(SELECTED).parent().unwrap()), tombstone);
    for (path, before) in other_jobs {
        assert_eq!(tree(&path), before);
    }
}

#[test]
fn missing_legacy_root_requires_every_missing_job_to_have_matching_retirement_evidence() {
    for mode in [
        "all-removed",
        "one-unexplained",
        "wrong-identity",
        "needs-review",
    ] {
        let case = Case::batch();
        for id in IDS {
            assert_eq!(case.remove(id, false, 0)["outcome"], "removed");
        }
        if mode == "all-removed" {
            let empty = case.history();
            for dry_run in [true, false] {
                let report = case.migrate(dry_run, 0);
                assert_eq!(report["counts"]["intentionally_removed"], 7);
                assert_eq!(report["applied"], false);
                assert_eq!(
                    case.history(),
                    empty,
                    "an empty legacy root must not recreate retired aliases"
                );
            }
        }
        if mode == "one-unexplained" {
            fs::remove_dir_all(case.journal(IDS[1]).parent().unwrap()).unwrap();
        }
        if mode == "wrong-identity" || mode == "needs-review" {
            let path = case.journal(IDS[1]);
            let mut journal = load(&path);
            if mode == "wrong-identity" {
                journal["original_identity"]["inode"] = json!(
                    journal["original_identity"]["inode"]
                        .as_u64()
                        .unwrap()
                        .checked_add(1)
                        .unwrap()
                );
            } else {
                journal["phase"] = json!("needs_review");
                journal["reason"] = json!("job_remove_identity_changed");
            }
            save(&path, &journal);
        }
        fs::remove_dir_all(case.legacy()).unwrap();
        let before = case.history();
        let docs = case.migration_bytes();
        let exit = if mode == "all-removed" { 0 } else { 1 };
        for dry_run in [true, false] {
            let report = case.migrate(dry_run, exit);
            if mode == "all-removed" {
                assert_eq!(report["counts"]["intentionally_removed"], 7);
                assert_eq!(report["applied"], false);
            } else {
                assert_eq!(report["inspection"]["partial"], true);
            }
            assert!(!case.legacy().exists());
            assert_eq!(case.history(), before);
            assert_eq!(case.migration_bytes(), docs);
        }
    }
}

#[test]
fn ordinary_v1_tombstone_cannot_acquire_alias_authority_from_a_new_migration_reference() {
    let case = Case::batch();
    let docs = case.migration_bytes();
    let parked = case.root().join("parked-migrations");
    fs::rename(case.jobs().join(".migrations"), &parked).unwrap();
    for name in ["running.json", "result.json"] {
        let path = case.job(SELECTED).join(name);
        let mut record = load(&path);
        record["job_directory"] = json!(case.job(SELECTED));
        save(&path, &record);
    }
    assert_eq!(case.remove(SELECTED, false, 0)["outcome"], "removed");
    let path = case.journal(SELECTED);
    let mut ordinary = load(&path);
    ordinary
        .as_object_mut()
        .unwrap()
        .remove("migration_aliases");
    save(&path, &ordinary);
    assert_eq!(ordinary["version"], 1);
    let ordinary_alias = tree(&case.alias(SELECTED));
    assert_eq!(
        case.remove(SELECTED, false, 0)["outcome"],
        "already_removed"
    );
    assert_eq!(tree(&case.alias(SELECTED)), ordinary_alias);
    fs::rename(&parked, case.jobs().join(".migrations")).unwrap();
    let alias = tree(&case.alias(SELECTED));
    let preserved = case.preserved();
    for dry_run in [true, false, false] {
        let report = case.remove(SELECTED, dry_run, 1);
        assert!(matches!(
            report["outcome"].as_str(),
            Some("refused" | "partial")
        ));
        assert_eq!(tree(&case.alias(SELECTED)), alias);
        assert!(!case.data(SELECTED).exists());
        let after = load(&path);
        assert_eq!(after["original_identity"], ordinary["original_identity"]);
        assert!(
            after
                .get("migration_aliases")
                .is_none_or(|v| v.as_array().is_some_and(Vec::is_empty))
        );
    }
    let migration = case.migrate(true, 1);
    assert_eq!(migration["inspection"]["partial"], true);
    assert_eq!(tree(&case.alias(SELECTED)), alias);
    case.unchanged(&preserved, &docs);
}

#[test]
fn legacy_lock_contention_is_bounded_and_does_not_retire_or_unlink() {
    let case = Case::batch();
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .open(case.legacy().join(".store.lock"))
        .unwrap();
    assert_eq!(
        unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) },
        0
    );
    eligible(&case.remove(SELECTED, true, 0));
    let before = case.history();
    let start = Instant::now();
    let report = case.remove(SELECTED, false, 1);
    assert_eq!(report["outcome"], "refused");
    assert!(start.elapsed() >= Duration::from_secs(4) && start.elapsed() < Duration::from_secs(8));
    assert_eq!(case.history(), before);
    assert!(case.job(SELECTED).is_dir());
    assert!(
        fs::symlink_metadata(case.alias(SELECTED))
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert_eq!(unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_UN) }, 0);
    assert_eq!(case.remove(SELECTED, false, 0)["outcome"], "removed");
}
