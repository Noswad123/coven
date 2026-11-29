//! Historical raw-byte maintenance expectations with live native CLI effects.
//! Authority expectations retain opaque integer/float spellings; serde never
//! encodes control bytes or supplies revisions.
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::Deserialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::CString,
    fs::{self, OpenOptions},
    io::Write,
    os::{
        fd::AsRawFd,
        unix::{
            ffi::OsStrExt,
            fs::{FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt, symlink},
            process::CommandExt,
        },
    },
    path::{Component, Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::{Duration, Instant},
};

const PIN: &str = "a6ab8bfa27a069e21bb6126c1a40f453b5dae252";
const CONTROL: &str = "state/execution/control.json";
const LOCK: &str = "state/.workspace.lock";
const RAW: &[u8] = include_bytes!("../retirement/fixtures/integration_execution_maintenance.json");
const PROVENANCE: &[u8] =
    include_bytes!("../retirement/fixtures/integration_execution_maintenance_provenance.json");
const MANIFEST: &[u8] =
    include_bytes!("../retirement/fixtures/integration_execution_maintenance_manifest.json");
static INTERRUPTED: AtomicBool = AtomicBool::new(false);

extern "C" fn interrupted(_: libc::c_int) {
    INTERRUPTED.store(true, Ordering::Relaxed);
}

struct Signals([libc::sighandler_t; 2]);
impl Signals {
    fn install() -> Self {
        let previous = unsafe {
            [
                libc::signal(libc::SIGINT, interrupted as *const () as libc::sighandler_t),
                libc::signal(
                    libc::SIGTERM,
                    interrupted as *const () as libc::sighandler_t,
                ),
            ]
        };
        assert!(previous.iter().all(|handler| *handler != libc::SIG_ERR));
        Self(previous)
    }
}
impl Drop for Signals {
    fn drop(&mut self) {
        unsafe {
            libc::signal(libc::SIGINT, self.0[0]);
            libc::signal(libc::SIGTERM, self.0[1]);
        }
    }
}
fn check_interruption() {
    assert!(
        !INTERRUPTED.load(Ordering::Relaxed),
        "maintenance interrupted; unwinding owned processes and fixtures"
    );
}

#[derive(Deserialize)]
struct Recipe {
    bytes: usize,
    segments: Vec<Value>,
}
#[derive(Deserialize)]
struct Node {
    path: PathBuf,
    mode: u32,
    kind: String,
    blob: Option<String>,
    target: Option<String>,
}
#[derive(Deserialize)]
struct Row {
    id: String,
    kind: String,
    workspace: PathBuf,
    argv: Vec<String>,
    before: String,
    after: String,
    code: i32,
    category: String,
    effect: String,
    profile: Option<String>,
    native_contains: Option<String>,
    creates_lock: bool,
    stdout: String,
    stderr: String,
    control_template: Option<Vec<Value>>,
    stdout_template: Option<Vec<Value>>,
    revision_prefix: Option<String>,
    archive_name: Option<String>,
    report_template: Option<Vec<Value>>,
    retry: Option<Value>,
    history: Option<String>,
}
#[derive(Deserialize)]
struct Corpus {
    schema_version: u32,
    historical_commit: String,
    rows: Vec<Row>,
    activities: Vec<Value>,
    blobs: BTreeMap<String, Recipe>,
    nodes: BTreeMap<String, Node>,
    trees: BTreeMap<String, Vec<String>>,
    summary: Value,
    original_summary_stdout: String,
}

fn sha(raw: &[u8]) -> String {
    format!("{:x}", Sha256::digest(raw))
}
fn exact(actual: &[u8], expected: &[u8], label: &str) {
    assert!(
        actual == expected,
        "{label}: raw bytes differ: actual {} bytes {}, historical {} bytes {}",
        actual.len(),
        sha(actual),
        expected.len(),
        sha(expected)
    );
}
fn relative(path: &Path) {
    assert!(
        path.components()
            .all(|part| matches!(part, Component::Normal(_))),
        "unsafe fixture path {path:?}"
    );
}
fn json(raw: &[u8]) -> Value {
    serde_json::from_slice(raw).unwrap()
}

fn presentation(raw: &[u8], argv: &[String]) {
    assert!(raw.is_ascii() && raw.ends_with(b"\n") && !raw.ends_with(b"\n\n"));
    coven::values::parse(raw, coven::values::Profile::Authority).unwrap();
    if argv
        .iter()
        .any(|arg| matches!(arg.as_str(), "--json" | "--js" | "--j"))
    {
        assert!(!raw[..raw.len() - 1].contains(&b'\n'));
        return;
    }
    // Independently render the original two-space presentation while preserving
    // object order, numeric lexemes and string escapes from the actual protocol.
    let mut compact = Vec::new();
    let (mut quoted, mut escaped) = (false, false);
    for &byte in raw {
        if quoted {
            compact.push(byte);
            if escaped {
                escaped = false;
            } else if byte == b'\\' {
                escaped = true;
            } else if byte == b'"' {
                quoted = false;
            }
        } else if byte == b'"' {
            quoted = true;
            compact.push(byte);
        } else if !byte.is_ascii_whitespace() {
            compact.push(byte);
        }
    }
    let mut pretty = Vec::new();
    let mut depth = 0usize;
    quoted = false;
    escaped = false;
    for (index, &byte) in compact.iter().enumerate() {
        if quoted {
            pretty.push(byte);
            if escaped {
                escaped = false;
            } else if byte == b'\\' {
                escaped = true;
            } else if byte == b'"' {
                quoted = false;
            }
            continue;
        }
        match byte {
            b'"' => {
                quoted = true;
                pretty.push(byte);
            }
            b'{' | b'[' => {
                pretty.push(byte);
                depth += 1;
                if !matches!(compact.get(index + 1), Some(b'}' | b']')) {
                    pretty.push(b'\n');
                    pretty.extend(vec![b' '; depth * 2]);
                }
            }
            b'}' | b']' => {
                depth = depth.checked_sub(1).unwrap();
                if !matches!(compact.get(index.wrapping_sub(1)), Some(b'{' | b'[')) {
                    pretty.push(b'\n');
                    pretty.extend(vec![b' '; depth * 2]);
                }
                pretty.push(byte);
            }
            b',' => {
                pretty.extend_from_slice(b",\n");
                pretty.extend(vec![b' '; depth * 2]);
            }
            b':' => pretty.extend_from_slice(b": "),
            _ => pretty.push(byte),
        }
    }
    pretty.push(b'\n');
    exact(raw, &pretty, "pretty presentation");
}

fn protocol(actual: &[u8], expected: &[u8], argv: &[String], label: &str) {
    presentation(actual, argv);
    // The original harness compares parsed values, not object key order or the
    // optional compact separator spaces. Persisted control stays byte-exact.
    assert_eq!(
        json(actual),
        json(expected),
        "{label}: complete historical protocol"
    );
}
fn uuid(value: &str) {
    assert_eq!(value.len(), 32);
    assert!(
        value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    );
    assert_eq!(&value[12..13], "4");
    assert!(matches!(value.as_bytes()[16], b'8' | b'9' | b'a' | b'b'));
}

impl Corpus {
    fn bytes(&self, key: &str) -> Vec<u8> {
        let recipe = &self.blobs[key];
        assert!(recipe.bytes < 128 * 1024 * 1024);
        let mut raw = Vec::with_capacity(recipe.bytes);
        for part in &recipe.segments {
            if let Some(literal) = part.get("literal") {
                raw.extend(STANDARD.decode(literal.as_str().unwrap()).unwrap());
            } else {
                let unit = STANDARD.decode(part["repeat"].as_str().unwrap()).unwrap();
                let count = part["count"].as_u64().unwrap() as usize;
                assert!(
                    !unit.is_empty()
                        && unit.len().checked_mul(count).unwrap() <= recipe.bytes - raw.len()
                );
                raw.extend(unit.repeat(count));
            }
            assert!(raw.len() <= recipe.bytes);
        }
        assert_eq!(raw.len(), recipe.bytes);
        assert_eq!(sha(&raw), key, "independent historical byte recipe");
        raw
    }

    fn template(&self, parts: &[Value], slots: &BTreeMap<&str, String>) -> Vec<u8> {
        let mut raw = Vec::new();
        for part in parts {
            if let Some(blob) = part.get("blob") {
                raw.extend(self.bytes(blob.as_str().unwrap()));
            } else {
                let slot = part["slot"].as_str().unwrap();
                assert!(matches!(
                    slot,
                    "cancel_id" | "cancelled_at" | "revision" | "archive_path"
                ));
                assert!(
                    part["path"].is_array(),
                    "structurally pinned expected-side slot"
                );
                let text = &slots[slot];
                assert!(
                    !text.contains(['"', '\\', '\n', '\r']),
                    "slot must be an unescaped JSON string"
                );
                raw.extend(text.as_bytes());
            }
        }
        raw
    }

    fn install(&self, tree: &str, root: &Path, suite: &Path) {
        let mut paths = BTreeSet::new();
        for key in &self.trees[tree] {
            let node = &self.nodes[key];
            relative(&node.path);
            assert!(paths.insert(node.path.clone()));
            let path = root.join(&node.path);
            match node.kind.as_str() {
                "directory" => fs::create_dir(&path).unwrap(),
                "file" => fs::write(&path, self.bytes(node.blob.as_ref().unwrap())).unwrap(),
                "symlink" => symlink(
                    node.target
                        .as_ref()
                        .unwrap()
                        .replace("${SUITE_ROOT}", suite.to_str().unwrap()),
                    &path,
                )
                .unwrap(),
                "fifo" => {
                    let path = CString::new(path.as_os_str().as_bytes()).unwrap();
                    assert_eq!(
                        unsafe { libc::mkfifo(path.as_ptr(), node.mode as libc::mode_t) },
                        0
                    );
                }
                kind => panic!("unexpected historical object {kind}"),
            }
            if node.kind != "symlink" {
                fs::set_permissions(path, fs::Permissions::from_mode(node.mode)).unwrap();
            }
        }
        assert!(paths.contains(Path::new("")));
    }

    fn expected_tree(&self, tree: &str, suite: &Path) -> BTreeMap<PathBuf, (u32, String)> {
        self.trees[tree]
            .iter()
            .map(|key| {
                let node = &self.nodes[key];
                let evidence = match node.kind.as_str() {
                    "file" => format!("file:{}", node.blob.as_ref().unwrap()),
                    "symlink" => format!(
                        "symlink:{}",
                        node.target
                            .as_ref()
                            .unwrap()
                            .replace("${SUITE_ROOT}", suite.to_str().unwrap())
                    ),
                    kind => kind.to_owned(),
                };
                (node.path.clone(), (node.mode, evidence))
            })
            .collect()
    }

    fn load() -> Self {
        assert_eq!(
            sha(RAW),
            "008e0e0605d37a6005d4db23ddab4f64e94db9b17f28f79978eecab800fdc5db"
        );
        assert_eq!(
            sha(PROVENANCE),
            "8ff8b1734ab6d7401f1979b09e1f89b81eee971ec45b0aa6317827edb510ecd0"
        );
        assert_eq!(
            sha(MANIFEST),
            "93ce124ff9e92dd7b251b41d3364270aee599cd97e85d24510d6d7625ac214bf"
        );
        let provenance = json(PROVENANCE);
        assert_eq!(provenance["historical_commit"], PIN);
        assert_eq!(provenance["corpus_sha256"], sha(RAW));
        assert_eq!(provenance["complete_capture_byte_equal"], true);
        assert_eq!(provenance["repeats"], 2);
        assert_eq!(provenance["manifest_sha256"], sha(MANIFEST));
        let manifest = json(MANIFEST);
        let sources = provenance["source_sha256"].as_object().unwrap();
        assert_eq!(
            sources
                .keys()
                .filter(|p| p.starts_with("runner/") && p.ends_with(".py"))
                .count(),
            25
        );
        assert_eq!(
            sources["tests/_execution_maintenance_parity.py"],
            "4c4ec61d4fc84ddb76700d27d71805e11ff5b78938b7a580b740f02522ffce82"
        );
        let corpus: Self = serde_json::from_slice(RAW).unwrap();
        assert_eq!(corpus.schema_version, 1);
        assert_eq!(corpus.historical_commit, PIN);
        assert_eq!(corpus.rows.len(), 213);
        assert_eq!(corpus.activities.len(), 229);
        assert_eq!(corpus.summary["cases"], 229);
        assert_eq!(corpus.summary["cli_cases"], 210);
        assert_eq!(manifest["summary"], corpus.summary);
        assert_eq!(
            manifest["activities"]
                .as_array()
                .unwrap()
                .iter()
                .map(|row| row["id"].as_str().unwrap())
                .collect::<Vec<_>>(),
            corpus
                .activities
                .iter()
                .map(|row| row["id"].as_str().unwrap())
                .collect::<Vec<_>>()
        );
        assert_eq!(
            provenance["row_ids"],
            Value::Array(
                corpus
                    .rows
                    .iter()
                    .map(|row| Value::String(row.id.clone()))
                    .collect()
            )
        );
        let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
        let mut ids = BTreeSet::new();
        for activity in &corpus.activities {
            assert!(ids.insert(activity["id"].as_str().unwrap()));
            *counts
                .entry(activity["category"].as_str().unwrap())
                .or_default() += 1;
        }
        assert_eq!(
            json(&serde_json::to_vec(&counts).unwrap()),
            corpus.summary["categories"]
        );
        assert_eq!(
            counts,
            BTreeMap::from([
                ("archive", 12),
                ("cancel", 6),
                ("complete_replay", 6),
                ("confirmation", 9),
                ("cross_workflow", 4),
                ("legacy_receipt", 2),
                ("lock_process_death", 1),
                ("native_profile_refusals", 4),
                ("oracle_cli_races", 12),
                ("oracle_private_fault_contracts", 3),
                ("parser", 46),
                ("precedence", 7),
                ("receipt", 36),
                ("source_independence", 81)
            ])
        );
        // Verify the independently observed original call identities as well as
        // the new manifest. Local private-fault callbacks account for 3/213.
        let inventory_raw =
            include_bytes!("../retirement/fixtures/integration_execution_inventory.json");
        assert_eq!(
            sha(inventory_raw),
            "98a4599ae62da6d3c3a5cb0f08b052abc3b3a6886096130632e8b229257ec98f"
        );
        let inventory = json(inventory_raw);
        let original = inventory["captures"]
            .as_array()
            .unwrap()
            .iter()
            .find(|v| v["driver"] == "_execution_maintenance_parity.py")
            .unwrap();
        for repeat in original["repeats"].as_array().unwrap() {
            let calls = repeat["calls"].as_array().unwrap();
            assert_eq!(calls.len(), 213);
            let names: Vec<_> = calls
                .iter()
                .filter(|v| v["function"] == "Suite.check")
                .map(|v| v["name"].as_str().unwrap())
                .collect();
            let current: Vec<_> = corpus
                .rows
                .iter()
                .filter(|row| row.kind == "cli")
                .map(|row| row.id.as_str())
                .collect();
            assert_eq!(names, current, "ordered original CLI inventory");
            assert_eq!(
                calls
                    .iter()
                    .filter_map(|row| row.get("name"))
                    .collect::<Vec<_>>(),
                manifest["original_observed_calls"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter_map(|row| row.get("name"))
                    .collect::<Vec<_>>()
            );
        }
        // Validate every recipe, including retained historical-only protocols.
        for key in corpus.blobs.keys() {
            corpus.bytes(key);
        }
        assert_eq!(
            corpus.original_summary_stdout,
            "c57be29ed34f9a4c4995b362780957f4fa50b721ae077e5c8644cdebc8155f53"
        );
        let summary = json(&corpus.bytes(&corpus.original_summary_stdout));
        assert_eq!(summary["cases"], 229);
        assert_eq!(summary["cli_cases"], 210);
        assert_eq!(summary["oracle_only"], true);
        assert_eq!(summary["native_executed"], false);
        assert!(summary["failures"].as_array().unwrap().is_empty());
        corpus
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Identity {
    mode: u32,
    inode: u64,
    device: u64,
    modified: (i64, i64),
    evidence: String,
}
fn inventory(root: &Path) -> BTreeMap<PathBuf, Identity> {
    fn visit(root: &Path, path: &Path, out: &mut BTreeMap<PathBuf, Identity>) {
        let info = fs::symlink_metadata(path).unwrap();
        let kind = info.file_type();
        let evidence = if kind.is_dir() {
            "directory".into()
        } else if kind.is_symlink() {
            format!("symlink:{}", fs::read_link(path).unwrap().to_str().unwrap())
        } else if kind.is_file() {
            format!("file:{}", sha(&fs::read(path).unwrap()))
        } else {
            assert!(kind.is_fifo());
            "fifo".into()
        };
        out.insert(
            path.strip_prefix(root).unwrap().to_path_buf(),
            Identity {
                mode: info.mode() & 0o7777,
                inode: info.ino(),
                device: info.dev(),
                modified: (info.mtime(), info.mtime_nsec()),
                evidence,
            },
        );
        if kind.is_dir() {
            for entry in fs::read_dir(path).unwrap() {
                visit(root, &entry.unwrap().path(), out);
            }
        }
    }
    let mut out = BTreeMap::new();
    visit(root, root, &mut out);
    out
}

struct Run(Option<tempfile::TempDir>);
impl Run {
    fn path(&self) -> &Path {
        self.0.as_ref().unwrap().path()
    }
}
impl Drop for Run {
    fn drop(&mut self) {
        if let Some(dir) = self.0.take() {
            let path = dir.path().to_path_buf();
            if let Err(error) = dir.close() {
                eprintln!("maintenance cleanup failed {path:?}: {error}");
                assert!(thread::panicking(), "fixture cleanup failed");
            }
        }
    }
}
fn run_dir() -> Run {
    let base = std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").unwrap()).join(".cache"))
        .join("agent-test-runs")
        .canonicalize()
        .unwrap();
    assert!(!base.starts_with("/tmp") && !base.starts_with("/dev/shm"));
    #[cfg(target_os = "linux")]
    {
        let path = CString::new(base.as_os_str().as_bytes()).unwrap();
        let mut info = std::mem::MaybeUninit::<libc::statfs>::uninit();
        assert_eq!(unsafe { libc::statfs(path.as_ptr(), info.as_mut_ptr()) }, 0);
        let info = unsafe { info.assume_init() };
        assert_ne!(info.f_type, libc::TMPFS_MAGIC);
        assert!(info.f_bavail as u128 * info.f_bsize as u128 > 512 * 1024 * 1024);
    }
    Run(Some(
        tempfile::Builder::new()
            .prefix("integration-maintenance-")
            .tempdir_in(base)
            .unwrap(),
    ))
}

struct Process {
    child: Child,
    stdout: PathBuf,
    stderr: PathBuf,
}
impl Drop for Process {
    fn drop(&mut self) {
        let killed = unsafe { libc::kill(-(self.child.id() as i32), libc::SIGKILL) };
        let error = std::io::Error::last_os_error();
        let kill_failed = killed != 0 && error.raw_os_error() != Some(libc::ESRCH);
        if kill_failed {
            eprintln!(
                "maintenance child-group cleanup failed for {}: {error}",
                self.child.id()
            );
        }
        let waited = self.child.wait();
        if let Err(error) = &waited {
            eprintln!(
                "maintenance child reap failed for {}: {error}",
                self.child.id()
            );
        }
        assert!(
            (!kill_failed && waited.is_ok()) || thread::panicking(),
            "owned maintenance child cleanup failed"
        );
    }
}
impl Process {
    fn start(mut command: Command, logs: &Path, label: &str) -> Self {
        let stdout = logs.join(format!("{label}.out"));
        let stderr = logs.join(format!("{label}.err"));
        command
            .stdin(Stdio::null())
            .stdout(Stdio::from(
                OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&stdout)
                    .unwrap(),
            ))
            .stderr(Stdio::from(
                OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&stderr)
                    .unwrap(),
            ))
            .process_group(0);
        unsafe {
            command.pre_exec(|| {
                let limit = libc::rlimit {
                    rlim_cur: 32 * 1024 * 1024,
                    rlim_max: 32 * 1024 * 1024,
                };
                if libc::setrlimit(libc::RLIMIT_FSIZE, &limit) == 0 {
                    Ok(())
                } else {
                    Err(std::io::Error::last_os_error())
                }
            });
        }
        Self {
            child: command.spawn().unwrap(),
            stdout,
            stderr,
        }
    }
    fn finish(&mut self) -> (i32, Vec<u8>, Vec<u8>) {
        let deadline = Instant::now() + Duration::from_secs(15);
        let code = loop {
            check_interruption();
            assert!(
                Instant::now() < deadline,
                "native maintenance child timeout"
            );
            assert!(fs::metadata(&self.stdout).unwrap().len() <= 32 * 1024 * 1024);
            assert!(fs::metadata(&self.stderr).unwrap().len() <= 65536);
            if let Some(exit) = self.child.try_wait().unwrap() {
                break exit.code().expect("child signal");
            }
            thread::sleep(Duration::from_millis(5));
        };
        unsafe {
            libc::kill(-(self.child.id() as i32), libc::SIGKILL);
        }
        assert!(fs::metadata(&self.stdout).unwrap().len() <= 32 * 1024 * 1024);
        assert!(fs::metadata(&self.stderr).unwrap().len() <= 65536);
        (
            code,
            fs::read(&self.stdout).unwrap(),
            fs::read(&self.stderr).unwrap(),
        )
    }
    fn blocked(&mut self) {
        assert!(
            self.child.try_wait().unwrap().is_none(),
            "contender exited before lock release"
        );
        assert_eq!(fs::metadata(&self.stdout).unwrap().len(), 0);
        assert_eq!(fs::metadata(&self.stderr).unwrap().len(), 0);
    }
}
fn command(binary: &str, argv: &[String], root: &Path, temp: &Path) -> Command {
    let mut command = Command::new(binary);
    command
        .args(argv)
        .current_dir(root)
        .env_clear()
        .env("LANG", "C.UTF-8")
        .env("COVEN_MULTIPLEXER", "")
        .env("PATH", temp.join("no-programs"))
        .env("PYTHONPATH", temp.join("no-python"))
        .env("TMPDIR", temp);
    command
}
fn history(binary: &str, root: &Path, logs: &Path, label: &str) -> (Value, Vec<u8>) {
    let args = vec![
        "execution".into(),
        "history".into(),
        root.to_str().unwrap().into(),
        "--json".into(),
    ];
    let mut child = Process::start(command(binary, &args, root, logs), logs, label);
    let (code, out, err) = child.finish();
    assert_eq!(code, 0, "history: {}", String::from_utf8_lossy(&err));
    assert!(err.is_empty());
    let canonical = coven::values::parse(&out, coven::values::Profile::Authority)
        .unwrap()
        .canonical()
        .unwrap();
    (json(&out), canonical)
}

fn execute_row(corpus: &Corpus, row: &Row, binary: &str, parent: &Path, index: usize) {
    let base = parent.join(format!("case-{index:03}"));
    fs::create_dir(&base).unwrap();
    let suite = base.join("suite");
    fs::create_dir(&suite).unwrap();
    let logs = base.join("logs");
    fs::create_dir(&logs).unwrap();
    relative(&row.workspace);
    let root = suite.join(&row.workspace);
    corpus.install(&row.before, &root, &suite);
    let before = inventory(&root);
    assert_eq!(
        before
            .iter()
            .map(|(p, v)| (p.clone(), (v.mode, v.evidence.clone())))
            .collect::<BTreeMap<_, _>>(),
        corpus.expected_tree(&row.before, &suite)
    );
    let argv: Vec<_> = row
        .argv
        .iter()
        .map(|arg| arg.replace("${SUITE_ROOT}", suite.to_str().unwrap()))
        .collect();
    let mut process = Process::start(command(binary, &argv, &root, &base), &logs, "cli");
    let (code, out, err) = process.finish();
    drop(process);
    assert_eq!(
        code,
        if row.profile.is_some() { 1 } else { row.code },
        "{}: {}",
        row.id,
        String::from_utf8_lossy(&err)
    );
    let mut expected_tree = corpus.expected_tree(
        if row.profile.is_some() {
            &row.before
        } else {
            &row.after
        },
        &suite,
    );
    if row.creates_lock {
        // The original explicitly excludes new lock mode from its comparison;
        // the native lock creator requests 0600 rather than Python's 0666.
        expected_tree.get_mut(Path::new(LOCK)).unwrap().0 = 0o600;
    }
    if row.profile.is_some() || row.code != 0 {
        assert!(
            out.is_empty() && !err.is_empty() && err.len() <= 65536,
            "{} refusal delivery",
            row.id
        );
        if let Some(diagnostic) = row.profile.as_ref().or(row.native_contains.as_ref()) {
            assert!(
                String::from_utf8_lossy(&err).contains(diagnostic),
                "{} expected {diagnostic}: {}",
                row.id,
                String::from_utf8_lossy(&err)
            );
        }
        assert!(corpus.bytes(&row.stdout).is_empty() || row.profile.is_some());
        assert!(!corpus.bytes(&row.stderr).is_empty() || row.profile.is_some());
    } else {
        assert!(
            err.is_empty(),
            "{}: {}",
            row.id,
            String::from_utf8_lossy(&err)
        );
        if argv.iter().any(|s| s == "--help") {
            assert!(
                out.is_ascii()
                    && String::from_utf8_lossy(&out)
                        .to_lowercase()
                        .contains("usage:")
            );
        } else if row.kind == "workflow" {
            assert!(out.starts_with(b"{") && out.ends_with(b"\n"));
            // Original workflow asserts task success and exact unchanged authority,
            // not equality of newly generated task IDs/timestamps across profiles.
            exact(
                &fs::read(root.join(CONTROL)).unwrap(),
                &corpus.bytes(
                    corpus.nodes[corpus.trees[&row.before]
                        .iter()
                        .find(|k| corpus.nodes[*k].path == Path::new(CONTROL))
                        .unwrap()]
                    .blob
                    .as_ref()
                    .unwrap(),
                ),
                &row.id,
            );
            let retry = row.retry.as_ref().unwrap();
            let args: Vec<_> = retry["argv"]
                .as_array()
                .unwrap()
                .iter()
                .map(|arg| {
                    arg.as_str()
                        .unwrap()
                        .replace("${SUITE_ROOT}", suite.to_str().unwrap())
                })
                .collect();
            let stable = inventory(&root);
            let mut child = Process::start(
                command(binary, &args, &root, &base),
                &logs,
                "source-free-retry",
            );
            let (code, out, err) = child.finish();
            assert_eq!(code, 0);
            assert!(err.is_empty());
            protocol(
                &out,
                &corpus.bytes(retry["stdout"].as_str().unwrap()),
                &args,
                "post-task-mutation original receipt retry",
            );
            let (_, report) = history(binary, &root, &logs, "workflow-history");
            exact(
                &report,
                &corpus.bytes(row.history.as_ref().unwrap()),
                "complete immutable workflow authority history",
            );
            assert_eq!(
                inventory(&root),
                stable,
                "receipt retry/history may not modify task or authority evidence"
            );
        } else if row.effect == "cancel" {
            let value = json(&out);
            let transition = &value["result"]["transition"];
            let cancel_id = transition["cancel_id"].as_str().unwrap();
            uuid(cancel_id);
            let stamp = transition["cancelled_at"].as_str().unwrap();
            assert!((20..=128).contains(&stamp.len()) && stamp.is_ascii());
            assert!(stamp.contains('T') && (stamp.ends_with("+00:00") || stamp.ends_with('Z')));
            let mut slots = BTreeMap::from([
                ("cancel_id", cancel_id.to_owned()),
                ("cancelled_at", stamp.to_owned()),
            ]);
            let control = corpus.template(row.control_template.as_ref().unwrap(), &slots);
            assert_eq!(control.last(), Some(&b'\n'));
            // Revision is derived solely from the independently captured canonical
            // protocol bytes plus the two explicitly permitted metadata slots.
            let revision = format!(
                "{}{}",
                row.revision_prefix.as_ref().unwrap(),
                sha(&control[..control.len() - 1])
            );
            slots.insert("revision", revision.clone());
            exact(
                &fs::read(root.join(CONTROL)).unwrap(),
                &control,
                &format!("{} exact published control", row.id),
            );
            protocol(
                &out,
                &corpus.template(row.stdout_template.as_ref().unwrap(), &slots),
                &argv,
                &row.id,
            );
            expected_tree.get_mut(Path::new(CONTROL)).unwrap().1 =
                format!("file:{}", sha(&control));
            let (report, report_raw) = history(binary, &root, &logs, "complete-history");
            assert_eq!(report["revision"], revision);
            exact(
                &report_raw,
                &corpus.template(row.report_template.as_ref().unwrap(), &slots),
                "complete historical report, receipts and extensions",
            );
            let stable = inventory(&root);
            let mut retry = Process::start(
                command(binary, &argv, &root, &base),
                &logs,
                "native-published-receipt-retry",
            );
            let (retry_code, retry_out, retry_err) = retry.finish();
            assert_eq!(retry_code, 0, "{} native-created receipt replay", row.id);
            assert!(retry_err.is_empty());
            presentation(&retry_out, &argv);
            let mut expected_retry =
                json(&corpus.template(row.stdout_template.as_ref().unwrap(), &slots));
            assert_eq!(expected_retry["delivery"]["replayed"], false);
            expected_retry["delivery"]["replayed"] = Value::Bool(true);
            assert_eq!(
                json(&retry_out),
                expected_retry,
                "{} exact native-created receipt replay",
                row.id
            );
            assert_eq!(
                inventory(&root),
                stable,
                "receipt retry must preserve all raw evidence and object identity"
            );
        } else if row.effect == "archive" {
            let value = json(&out);
            let destination = PathBuf::from(value["archive_path"].as_str().unwrap());
            assert_eq!(destination.parent(), Some(root.join("state").as_path()));
            let name = destination.file_name().unwrap().to_str().unwrap();
            uuid(name.strip_prefix("execution-pending-archive-").unwrap());
            protocol(
                &out,
                &corpus.template(
                    row.stdout_template.as_ref().unwrap(),
                    &BTreeMap::from([("archive_path", destination.to_str().unwrap().to_owned())]),
                ),
                &argv,
                &row.id,
            );
            let old = Path::new("state").join(row.archive_name.as_ref().unwrap());
            let new = Path::new("state").join(name);
            expected_tree = expected_tree
                .into_iter()
                .map(|(path, value)| {
                    (
                        path.strip_prefix(&old)
                            .map(|tail| new.join(tail))
                            .unwrap_or(path),
                        value,
                    )
                })
                .collect();
        } else {
            protocol(&out, &corpus.bytes(&row.stdout), &argv, &row.id);
        }
    }
    let after = inventory(&root);
    if row.kind != "workflow" {
        assert_eq!(
            after
                .iter()
                .map(|(p, v)| (p.clone(), (v.mode, v.evidence.clone())))
                .collect::<BTreeMap<_, _>>(),
            expected_tree,
            "{} complete effect tree",
            row.id
        );
    }
    if row.effect == "archive" && code == 0 {
        let archived = after
            .keys()
            .find(|path| {
                path.parent() == Some(Path::new("state"))
                    && path
                        .to_string_lossy()
                        .starts_with("state/execution-pending-archive-")
            })
            .unwrap();
        for (path, original) in &before {
            if let Ok(tail) = path.strip_prefix("state/execution") {
                assert_eq!(
                    &after[&archived.join(tail)],
                    original,
                    "{} moved evidence identity",
                    row.id
                );
            }
        }
    }
    for (path, original) in &before {
        if row.effect == "archive" && code == 0 && path.starts_with("state/execution") {
            continue;
        }
        let current = &after[path];
        if row.effect == "cancel" && code == 0 {
            if path == Path::new(CONTROL) {
                assert_eq!(current.mode, original.mode);
                assert_ne!(current.inode, original.inode, "atomic replacement");
                continue;
            }
            if path == Path::new("state/execution") {
                assert_eq!(current.inode, original.inode);
                continue;
            }
        }
        if row.kind == "workflow" && path != Path::new(CONTROL) {
            continue;
        }
        if (row.effect == "archive" && code == 0 && path == Path::new("state"))
            || (row.creates_lock && matches!(path.to_str().unwrap(), "" | "state"))
        {
            continue;
        }
        assert_eq!(
            current, original,
            "{} secondary write or metadata change: {path:?}",
            row.id
        );
    }
    assert!(!row.category.is_empty());
    fs::remove_dir_all(base).unwrap();
}

fn wait(path: &Path) {
    let deadline = Instant::now() + Duration::from_secs(4);
    while !path.exists() {
        check_interruption();
        assert!(Instant::now() < deadline, "IPC timeout {path:?}");
        thread::sleep(Duration::from_millis(5));
    }
}

fn publish_status(path: &Path, payload: &[u8]) {
    publish_status_with(path, payload, || {});
}

fn publish_status_with(path: &Path, payload: &[u8], before_publish: impl FnOnce()) {
    let mut staged = tempfile::Builder::new()
        .prefix(".maintenance-status-")
        .tempfile_in(path.parent().unwrap())
        .unwrap();
    staged.write_all(payload).unwrap();
    // into_temp_path closes the file; only the final rename exposes its payload.
    let staged = staged.into_temp_path();
    before_publish();
    fs::rename(&staged, path).unwrap();
}

fn wait_status(path: &Path, expected: &str) {
    wait(path);
    assert_eq!(fs::read_to_string(path).unwrap(), expected);
}

#[test]
fn maintenance_status_publication_waits_for_complete_payload() {
    let run = run_dir();
    let path = run.path().join("held");
    let payload = "17:234567890123456789";
    let (ready_tx, ready_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    thread::scope(|scope| {
        let writer_path = &path;
        let writer = scope.spawn(move || {
            publish_status_with(writer_path, payload.as_bytes(), || {
                ready_tx.send(()).unwrap();
                release_rx.recv_timeout(Duration::from_secs(4)).unwrap();
            });
        });
        ready_rx.recv_timeout(Duration::from_secs(4)).unwrap();
        assert!(!path.exists(), "status became visible before publication");
        let staged: Vec<_> = fs::read_dir(run.path()).unwrap().collect();
        assert_eq!(staged.len(), 1);
        exact(
            &fs::read(staged[0].as_ref().unwrap().path()).unwrap(),
            payload.as_bytes(),
            "closed staged correlation payload",
        );
        release_tx.send(()).unwrap();
        writer.join().unwrap();
    });
    wait_status(&path, payload);
    assert_eq!(fs::read_dir(run.path()).unwrap().count(), 1);
}

/// Independent libc-only flock holder. Invoked by the parent's exact ignored
/// self-exec entry, never via a production WorkspaceGuard or Python helper.
pub fn os_contender() {
    assert_eq!(
        std::env::args().skip(1).collect::<Vec<_>>(),
        [
            "--ignored",
            "--exact",
            "maintenance_independent_os_contender",
            "--nocapture"
        ]
    );
    let root = PathBuf::from(std::env::var_os("COVEN_MAINTENANCE_ROOT").unwrap());
    let ipc = PathBuf::from(std::env::var_os("COVEN_MAINTENANCE_IPC").unwrap());
    assert_eq!(
        std::env::var("COVEN_MAINTENANCE_PARENT")
            .unwrap()
            .parse::<u32>()
            .unwrap(),
        unsafe { libc::getppid() } as u32
    );
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(root.join(LOCK))
        .unwrap();
    let metadata = lock.metadata().unwrap();
    assert!(metadata.is_file());
    let mode = if std::env::var("COVEN_MAINTENANCE_SHARED").unwrap() == "yes" {
        libc::LOCK_SH
    } else {
        libc::LOCK_EX
    };
    assert_eq!(unsafe { libc::flock(lock.as_raw_fd(), mode) }, 0);
    let correlation = format!("{}:{}", metadata.dev(), metadata.ino());
    publish_status(&ipc.join("held"), correlation.as_bytes());
    wait_status(&ipc.join("release"), &correlation);
    assert_eq!(unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_UN) }, 0);
}

fn holder(root: &Path, ipc: &Path, shared: bool) -> Process {
    fs::create_dir(ipc).unwrap();
    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .args([
            "--ignored",
            "--exact",
            "maintenance_independent_os_contender",
            "--nocapture",
        ])
        .env_clear()
        .env("COVEN_MAINTENANCE_ROOT", root)
        .env("COVEN_MAINTENANCE_IPC", ipc)
        .env("COVEN_MAINTENANCE_PARENT", std::process::id().to_string())
        .env(
            "COVEN_MAINTENANCE_SHARED",
            if shared { "yes" } else { "no" },
        )
        .env("TMPDIR", ipc)
        .env("LANG", "C.UTF-8");
    let process = Process::start(command, ipc, "holder");
    let metadata = fs::metadata(root.join(LOCK)).unwrap();
    wait_status(
        &ipc.join("held"),
        &format!("{}:{}", metadata.dev(), metadata.ino()),
    );
    process
}

fn opened(child: &mut Process, root: &Path) {
    #[cfg(target_os = "linux")]
    {
        let metadata = fs::metadata(root.join(LOCK)).unwrap();
        let deadline = Instant::now() + Duration::from_secs(4);
        loop {
            child.blocked();
            if fs::read_dir(format!("/proc/{}/fd", child.child.id()))
                .unwrap()
                .any(|entry| {
                    entry
                        .ok()
                        .and_then(|entry| fs::metadata(entry.path()).ok())
                        .is_some_and(|info| {
                            info.dev() == metadata.dev() && info.ino() == metadata.ino()
                        })
                })
            {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "CLI did not open persistent lock"
            );
            thread::sleep(Duration::from_millis(5));
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = root;
        thread::sleep(Duration::from_millis(200));
        child.blocked();
    }
}
fn cancel(root: &Path, attempt: &str, revision: &str, key: &str, reason: &str) -> Vec<String> {
    [
        "task",
        "attempt",
        "cancel",
        root.to_str().unwrap(),
        attempt,
        "--reason",
        reason,
        "--expect-execution-revision",
        revision,
        "--request-id",
        key,
        "--json",
    ]
    .map(str::to_owned)
    .into()
}

fn race(corpus: &Corpus, activity: &Value, binary: &str, parent: &Path, ordinal: usize) {
    for winner in 0..2 {
        let base = parent.join(format!("race-{ordinal}-{winner}"));
        fs::create_dir(&base).unwrap();
        let root = base.join("workspace");
        corpus.install(activity["before"].as_str().unwrap(), &root, &base);
        let original = inventory(&root);
        let raw_before = fs::read(root.join(CONTROL)).unwrap();
        let before_value = json(&raw_before);
        let generation = before_value["generation"].as_u64().unwrap();
        let attempt = activity["attempt"].as_str().unwrap();
        let revision = activity["revision"].as_str().unwrap();
        let scenario = activity["id"].as_str().unwrap().rsplit('/').next().unwrap();
        let key = if matches!(scenario, "same-key" | "key-conflict") {
            "shared"
        } else {
            "python"
        };
        let first = cancel(
            &root,
            attempt,
            revision,
            key,
            "  exact \u{03bb} \u{1f98a}  ",
        );
        let second = match scenario {
            "add" => vec![
                "task".into(),
                "add".into(),
                root.to_str().unwrap().into(),
                "Unrelated race task".into(),
                "--json".into(),
            ],
            "assign" => vec![
                "task".into(),
                "assign".into(),
                root.to_str().unwrap().into(),
                "zeta".into(),
                "other".into(),
                "--json".into(),
            ],
            "import" => vec![
                "state".into(),
                "import-tasks".into(),
                root.to_str().unwrap().into(),
                "--expect-revision".into(),
                format!(
                    "tasks-sha256:{}",
                    sha(&fs::read(root.join("state/tasks.json")).unwrap())
                ),
                "--json".into(),
            ],
            _ => cancel(
                &root,
                attempt,
                revision,
                if scenario == "CAS" { "native" } else { key },
                if scenario == "key-conflict" {
                    "changed"
                } else {
                    "  exact \u{03bb} \u{1f98a}  "
                },
            ),
        };
        // Both CLIs must attempt the same actual inode behind an independent OS
        // owner. Native locking uses LOCK_NB retries: pausing one blocked retry
        // establishes each winning order without substituting a frozen outcome.
        let mut owner = holder(&root, &base.join("ipc"), false);
        let mut children = [
            Process::start(command(binary, &first, &root, &base), &base, "first"),
            Process::start(command(binary, &second, &root, &base), &base, "second"),
        ];
        for child in &mut children {
            opened(child, &root);
        }
        thread::sleep(Duration::from_millis(80));
        for child in &mut children {
            child.blocked();
        }
        assert_eq!(
            inventory(&root),
            original,
            "blocked native contenders must not publish an attempt, receipt or task change"
        );
        let loser = 1 - winner;
        assert_eq!(
            unsafe { libc::kill(children[loser].child.id() as i32, libc::SIGSTOP) },
            0
        );
        let mut stopped = 0;
        assert_eq!(
            unsafe {
                libc::waitpid(
                    children[loser].child.id() as i32,
                    &mut stopped,
                    libc::WUNTRACED,
                )
            },
            children[loser].child.id() as i32
        );
        assert!(libc::WIFSTOPPED(stopped));
        publish_status(
            &base.join("ipc/release"),
            format!(
                "{}:{}",
                original[Path::new(LOCK)].device,
                original[Path::new(LOCK)].inode
            )
            .as_bytes(),
        );
        assert_eq!(owner.finish().0, 0);
        let winning = children[winner].finish();
        assert_eq!(
            unsafe { libc::kill(children[loser].child.id() as i32, libc::SIGCONT) },
            0
        );
        let losing = children[loser].finish();
        let outputs = if winner == 0 {
            [winning, losing]
        } else {
            [losing, winning]
        };
        if matches!(scenario, "CAS" | "same-key" | "key-conflict") {
            assert_eq!(outputs[winner].0, 0);
            assert_eq!(outputs[loser].0, if scenario == "same-key" { 0 } else { 1 });
            if scenario == "same-key" {
                let values = [json(&outputs[0].1), json(&outputs[1].1)];
                assert_eq!(values[0]["result"], values[1]["result"]);
                assert_eq!(values[winner]["delivery"]["replayed"], false);
                assert_eq!(values[loser]["delivery"]["replayed"], true);
            } else {
                assert!(outputs[loser].1.is_empty() && !outputs[loser].2.is_empty());
            }
        } else {
            assert_eq!(outputs[0].0, 0);
            let expected = if scenario != "add" && winner == 1 {
                1
            } else {
                0
            };
            assert_eq!(
                outputs[1].0,
                expected,
                "{scenario}: {}",
                String::from_utf8_lossy(&outputs[1].2)
            );
            if expected == 1 {
                assert!(
                    outputs[1].1.is_empty()
                        && String::from_utf8_lossy(&outputs[1].2).contains("prepared")
                );
                assert_eq!(
                    inventory(&root)[Path::new("state/tasks.json")].evidence,
                    original[Path::new("state/tasks.json")].evidence
                );
                let mut retry =
                    Process::start(command(binary, &second, &root, &base), &base, "retry");
                assert_eq!(retry.finish().0, 0);
            }
        }
        let cancel_output = if matches!(scenario, "CAS" | "same-key" | "key-conflict") {
            &outputs[winner]
        } else {
            &outputs[0]
        };
        let envelope = json(&cancel_output.1);
        let cancel_id = envelope["result"]["transition"]["cancel_id"]
            .as_str()
            .unwrap();
        uuid(cancel_id);
        let stamp = envelope["result"]["transition"]["cancelled_at"]
            .as_str()
            .unwrap();
        assert!((20..=128).contains(&stamp.len()) && stamp.is_ascii() && stamp.contains('T'));
        let mut slots = BTreeMap::from([
            ("cancel_id", cancel_id.to_owned()),
            ("cancelled_at", stamp.to_owned()),
        ]);
        let variant = &activity["variants"][winner];
        let parts: Vec<Value> =
            serde_json::from_value(variant["control_template"].clone()).unwrap();
        let expected_control = corpus.template(&parts, &slots);
        let revision = format!(
            "{}{}",
            variant["revision_prefix"].as_str().unwrap(),
            sha(&expected_control[..expected_control.len() - 1])
        );
        slots.insert("revision", revision.clone());
        let control = fs::read(root.join(CONTROL)).unwrap();
        exact(
            &control,
            &expected_control,
            "real race full independently captured successor, predecessor history, request key and receipt",
        );
        let value = json(&control);
        assert_eq!(value["generation"].as_u64().unwrap(), generation + 1);
        let old = before_value["history"].as_array().unwrap();
        assert_eq!(&value["history"].as_array().unwrap()[..old.len()], old);
        assert_eq!(value["extensions"], before_value["extensions"]);
        assert_eq!(
            value["history"].as_array().unwrap().last().unwrap()["binding"]["operation"],
            "cancel"
        );
        let final_result = &value["history"].as_array().unwrap().last().unwrap()["result"];
        for (side, output) in outputs.iter().enumerate() {
            if output.0 == 0
                && (side == 0 || matches!(scenario, "CAS" | "same-key" | "key-conflict"))
            {
                assert_eq!(&json(&output.1)["result"], final_result);
            }
        }
        let (report, report_raw) = history(binary, &root, &base, "full-history");
        assert_eq!(report["generation"].as_u64().unwrap(), generation + 1);
        assert_eq!(report["revision"], revision);
        let parts: Vec<Value> = serde_json::from_value(variant["report_template"].clone()).unwrap();
        exact(
            &report_raw,
            &corpus.template(&parts, &slots),
            "race complete historical history, receipt and source-free result",
        );
        let named = fs::metadata(root.join(LOCK)).unwrap();
        assert_eq!(
            (named.dev(), named.ino()),
            (
                original[Path::new(LOCK)].device,
                original[Path::new(LOCK)].inode
            )
        );
        drop(children);
        drop(owner);
        fs::remove_dir_all(base).unwrap();
    }
}

fn death(corpus: &Corpus, activity: &Value, binary: &str, parent: &Path) {
    for shared in [false, true] {
        let base = parent.join(format!("death-{shared}"));
        fs::create_dir(&base).unwrap();
        let root = base.join("workspace");
        corpus.install(activity["before"].as_str().unwrap(), &root, &base);
        let before = inventory(&root);
        let mut owner = holder(&root, &base.join("ipc"), shared);
        let args = vec![
            "execution".into(),
            "recover".into(),
            root.to_str().unwrap().into(),
            "--confirm-authority".into(),
            "--expect-execution-revision".into(),
            activity["revision"].as_str().unwrap().into(),
            "--json".into(),
        ];
        let mut writer = Process::start(command(binary, &args, &root, &base), &base, "writer");
        opened(&mut writer, &root);
        thread::sleep(Duration::from_millis(150));
        writer.blocked();
        assert_eq!(
            unsafe { libc::kill(owner.child.id() as i32, libc::SIGKILL) },
            0
        );
        assert!(!owner.child.wait().unwrap().success());
        let (code, out, err) = writer.finish();
        assert_eq!(code, 0);
        assert!(err.is_empty());
        assert_eq!(json(&out)["outcome"], "confirmed");
        assert_eq!(
            inventory(&root),
            before,
            "owner death must preserve authority and persistent inode"
        );
        let reacquired = OpenOptions::new()
            .read(true)
            .write(true)
            .open(root.join(LOCK))
            .unwrap();
        assert_eq!(
            unsafe { libc::flock(reacquired.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) },
            0
        );
        drop(reacquired);
        drop(writer);
        drop(owner);
        fs::remove_dir_all(base).unwrap();
    }
}

pub fn run(binary: &str) {
    let _signals = Signals::install();
    let corpus = Corpus::load();
    let run = run_dir();
    for (index, row) in corpus.rows.iter().enumerate() {
        check_interruption();
        execute_row(&corpus, row, binary, run.path(), index);
    }
    let mut races = 0;
    let mut deaths = 0;
    let mut historical = 0;
    for activity in &corpus.activities {
        match activity["kind"].as_str().unwrap() {
            "race" => {
                race(&corpus, activity, binary, run.path(), races);
                races += 1;
            }
            "death" => {
                death(&corpus, activity, binary, run.path());
                deaths += 1;
            }
            "historical-only" => {
                assert!(
                    activity["disposition"]
                        .as_str()
                        .unwrap()
                        .contains("not native fault proof")
                );
                historical += 1;
            }
            "cli" | "workflow" => (),
            kind => panic!("unhandled activity {kind}"),
        }
    }
    assert_eq!((races, deaths, historical), (12, 1, 3));
    println!(
        "maintenance: 229 original activities, 210 original CLI checks + 3 workflow operations; 12 real races in both winning orders; exclusive/shared owner death and reacquisition; 3 historical-only private faults (native owner fault gates required)"
    );
}
