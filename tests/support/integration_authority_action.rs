//! Complete independently captured action/ledger read-only integration matrices.
//! Expected bytes use captured preimages and narrowly typed metadata bindings;
//! neither candidate output nor a production expected-value encoder is used.
#![allow(dead_code)] // Shared by two integration test binaries.
use base64::{Engine, engine::general_purpose::STANDARD};
use coven::values::{self, Profile, Value};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::{CString, OsString},
    fs::{self, File, OpenOptions},
    io::{Read, Seek, SeekFrom},
    os::{
        fd::AsRawFd,
        unix::{
            ffi::{OsStrExt, OsStringExt},
            fs::{FileExt, FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt},
            process::CommandExt,
        },
    },
    path::{Component, Path, PathBuf},
    process::{Child, Command, ExitStatus, Stdio},
    time::{Duration, Instant},
};

const PIN: &str = "a6ab8bfa27a069e21bb6126c1a40f453b5dae252";
const CHILD_ROOT: &str = "COVEN_AUTHORITY_READONLY_CHILD_ROOT";
const MAX_BYTES: usize = 64 * 1024 * 1024;

fn sha(raw: &[u8]) -> String {
    format!("{:x}", Sha256::digest(raw))
}
fn exact(actual: &[u8], expected: &[u8], context: &str) {
    assert!(
        actual == expected,
        "{context}: actual {} bytes {}, expected {} bytes {}",
        actual.len(),
        sha(actual),
        expected.len(),
        sha(expected)
    );
}
fn decode(raw: &str) -> Vec<u8> {
    STANDARD.decode(raw).unwrap()
}
fn relative(path: &Path) {
    assert!(!path.as_os_str().is_empty());
    assert!(
        path.components()
            .all(|part| matches!(part, Component::Normal(_) | Component::CurDir))
    );
}
fn relative_bytes(encoded: &str) -> PathBuf {
    let path = PathBuf::from(OsString::from_vec(decode(encoded)));
    relative(&path);
    path
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Part {
    Literal {
        literal: String,
    },
    Repeat {
        repeat: String,
        count: usize,
    },
    Reference {
        r#ref: String,
    },
    Root {
        root: bool,
    },
    Stat {
        stat: String,
        path: String,
        add: String,
        original: String,
    },
}
#[derive(Deserialize)]
struct Expression {
    kind: String,
    bytes: usize,
    sha256: String,
    #[serde(default)]
    parts: Vec<Part>,
    data: Option<String>,
    prefix: Option<String>,
    checkpoint: Option<String>,
}
#[derive(Deserialize)]
struct Entry {
    path: String,
    kind: String,
    mode: u32,
    device: u64,
    inode: u64,
    mtime_ns: i64,
    data: Option<String>,
    target: Option<String>,
}
#[derive(Deserialize)]
struct SdkView {
    revision: String,
    tasks: String,
    projection: String,
}
#[derive(Deserialize)]
struct Case {
    id: String,
    category: String,
    tree: Vec<Entry>,
    workspace: String,
    cwd: String,
    argv: Vec<String>,
    action_id: Option<String>,
    exit_status: Option<i32>,
    native_error: Option<String>,
    stderr_contains: Option<String>,
    cli_expected: Option<String>,
    sdk_expected: Option<String>,
    sdk_policy: Option<String>,
    sdk: Option<SdkView>,
    python_report: Option<String>,
    python_report_utf8: Option<String>,
    guard_control_ascii: Option<String>,
    guard_unselected_ascii: Option<String>,
    python_error: Option<String>,
    checkpoint_diagnostic: Option<String>,
    python_stdout: Option<String>,
    python_stderr: Option<String>,
    non_root_only: bool,
    #[serde(default)]
    require_empty_stdout: bool,
}
#[derive(Deserialize)]
struct Corpus {
    schema_version: u32,
    historical_commit: String,
    family: String,
    original_root: String,
    cases: Vec<Case>,
    counts: BTreeMap<String, usize>,
    nodes: BTreeMap<String, Expression>,
    original_summary_stdout: String,
    original_summary_sha256: String,
    original_assertion_lines: Vec<usize>,
    rebound_reference_cases: Option<usize>,
}
#[derive(Deserialize)]
struct Provenance {
    schema_version: u32,
    historical_commit: String,
    corpus_sha256: String,
    source_sha256: BTreeMap<String, String>,
    case_ids: Vec<String>,
    counts: BTreeMap<String, usize>,
    repeated_captures: usize,
    expected_metadata_rebound_equal: bool,
    normalized_rows: Vec<String>,
}

impl Corpus {
    fn load(family: &str) -> Self {
        let (raw, provenance): (&[u8], &[u8]) = match family {
            "action" => (
                include_bytes!("../retirement/fixtures/integration_authority_action.json"),
                include_bytes!(
                    "../retirement/fixtures/integration_authority_action_provenance.json"
                ),
            ),
            "ledger" => (
                include_bytes!("../retirement/fixtures/integration_authority_ledger.json"),
                include_bytes!(
                    "../retirement/fixtures/integration_authority_ledger_provenance.json"
                ),
            ),
            _ => panic!("unknown read-only matrix"),
        };
        let provenance: Provenance = serde_json::from_slice(provenance).unwrap();
        assert_eq!(provenance.schema_version, 1);
        assert_eq!(provenance.historical_commit, PIN);
        assert_eq!(sha(raw), provenance.corpus_sha256);
        assert_eq!(
            provenance
                .source_sha256
                .keys()
                .filter(|path| path.starts_with("runner/"))
                .count(),
            25
        );
        assert!(
            provenance
                .source_sha256
                .contains_key(&format!("tests/_{}_parity.py", family))
        );
        assert_eq!(provenance.repeated_captures, 2);
        assert!(provenance.expected_metadata_rebound_equal);
        let corpus: Self = serde_json::from_slice(raw).unwrap();
        assert_eq!(corpus.schema_version, 1);
        assert_eq!(corpus.historical_commit, PIN);
        assert_eq!(corpus.family, family);
        if family == "action" {
            assert_eq!(corpus.rebound_reference_cases, Some(127));
        }
        assert_eq!(
            sha(corpus.original_summary_stdout.as_bytes()),
            corpus.original_summary_sha256
        );
        let count = if family == "action" { 132 } else { 94 };
        assert_eq!(corpus.cases.len(), count);
        assert_eq!(provenance.normalized_rows.len(), count);
        let ids: Vec<_> = corpus.cases.iter().map(|case| case.id.clone()).collect();
        assert_eq!(ids, provenance.case_ids);
        assert_eq!(ids.iter().collect::<BTreeSet<_>>().len(), count);
        let id_hash = if family == "action" {
            "e10d08ef64bda69010ad61410a48637f01e64fd342f9d61ce0c9bbb30bc8d775"
        } else {
            "9d40ed5d728050eba6a4614c149beca532e6b02e4d55d597563167cd5a5f4179"
        };
        assert_eq!(
            sha(ids.join("\n").as_bytes()),
            id_hash,
            "ordered original scenario IDs"
        );
        let expected_counts: BTreeMap<String, usize> = if family == "action" {
            vec![
                ("cli_refusals", 5),
                ("control_refusals", 53),
                ("parity", 54),
                ("profile_refusals", 16),
                ("resource_refusals", 4),
            ]
        } else {
            vec![
                ("original-parser-refusal", 4),
                ("original-pending-refusal", 1),
                ("original-utf16-profile", 1),
                ("python-comparison", 88),
            ]
        }
        .into_iter()
        .map(|(name, count)| (name.to_owned(), count))
        .collect();
        assert_eq!(corpus.counts, expected_counts);
        assert_eq!(corpus.counts, provenance.counts);
        let mut original = Evaluator::new(&corpus, Path::new(&corpus.original_root), true);
        for (key, node) in &corpus.nodes {
            assert!(node.bytes <= MAX_BYTES);
            let raw = original.get(key);
            assert_eq!(raw.len(), node.bytes, "captured expression length");
            assert_eq!(sha(&raw), node.sha256, "captured expression preimage");
        }
        let mut counts = BTreeMap::<String, usize>::new();
        let mut privileged = Vec::new();
        for case in &corpus.cases {
            let mut paths = BTreeMap::new();
            for entry in &case.tree {
                let path = relative_bytes(&entry.path);
                assert_eq!(entry.mode & !0o7777, 0);
                assert!(paths.insert(path, &entry.kind).is_none());
                match entry.kind.as_str() {
                    "file" => assert!(corpus.nodes.contains_key(entry.data.as_ref().unwrap())),
                    "symlink" => assert!(corpus.nodes.contains_key(entry.target.as_ref().unwrap())),
                    "directory" | "fifo" => {}
                    _ => panic!("unknown historical namespace type"),
                }
            }
            assert_eq!(
                paths.get(Path::new(".")).map(|value| value.as_str()),
                Some("directory")
            );
            for key in [&case.workspace, &case.cwd]
                .into_iter()
                .chain(case.argv.iter())
            {
                assert!(corpus.nodes.contains_key(key));
            }
            for key in [
                &case.cli_expected,
                &case.sdk_expected,
                &case.python_report,
                &case.python_report_utf8,
                &case.guard_control_ascii,
                &case.guard_unselected_ascii,
                &case.python_error,
                &case.checkpoint_diagnostic,
                &case.python_stdout,
                &case.python_stderr,
            ]
            .into_iter()
            .flatten()
            {
                assert!(corpus.nodes.contains_key(key));
            }
            if let Some(view) = &case.sdk {
                assert!(
                    corpus.nodes.contains_key(&view.tasks)
                        && corpus.nodes.contains_key(&view.projection)
                );
                assert_eq!(
                    sha(&original.get(&view.tasks)),
                    view.revision.rsplit(':').next().unwrap()
                );
            }
            if case.non_root_only {
                privileged.push(case.id.as_str());
            }
            *counts.entry(case.category.clone()).or_default() += 1;
        }
        assert_eq!(counts, corpus.counts);
        assert_eq!(
            privileged,
            if family == "action" {
                vec![
                    "claimed-bundle-unavailable",
                    "claimed-checkpoint-unavailable",
                ]
            } else {
                vec![]
            }
        );
        // Independently pin original uncounted resource/control-flow guards.
        if family == "action" {
            for line in [493, 507, 528, 547, 548, 552, 553, 556] {
                assert!(corpus.original_assertion_lines.contains(&line));
            }
        } else {
            for line in [262, 264, 279, 304] {
                assert!(corpus.original_assertion_lines.contains(&line));
            }
        }
        drop(original);
        corpus
    }
}

struct Evaluator<'a> {
    corpus: &'a Corpus,
    root: &'a Path,
    original: bool,
    cache: BTreeMap<String, Vec<u8>>,
    active: BTreeSet<String>,
}
impl<'a> Evaluator<'a> {
    fn new(corpus: &'a Corpus, root: &'a Path, original: bool) -> Self {
        Self {
            corpus,
            root,
            original,
            cache: BTreeMap::new(),
            active: BTreeSet::new(),
        }
    }
    fn get(&mut self, key: &str) -> Vec<u8> {
        if let Some(raw) = self.cache.get(key) {
            return raw.clone();
        }
        assert!(
            self.active.len() < 256 && self.active.insert(key.to_owned()),
            "cyclic expression"
        );
        let corpus = self.corpus;
        let node = &corpus.nodes[key];
        let raw = match node.kind.as_str() {
            "bytes" | "concat" => {
                let mut raw = Vec::new();
                for part in &node.parts {
                    let bytes = match part {
                        Part::Literal { literal } => decode(literal),
                        Part::Repeat { repeat, count } => {
                            let unit = decode(repeat);
                            assert!(
                                !unit.is_empty()
                                    && unit.len().checked_mul(*count).unwrap() <= MAX_BYTES
                            );
                            unit.repeat(*count)
                        }
                        Part::Reference { r#ref } => self.get(r#ref),
                        Part::Root { root } => {
                            assert!(*root);
                            self.root.as_os_str().as_bytes().to_vec()
                        }
                        Part::Stat {
                            stat,
                            path,
                            add,
                            original,
                        } => {
                            let path = relative_bytes(path);
                            assert!(matches!(stat.as_str(), "device" | "inode"));
                            let add: u128 = add.parse().unwrap();
                            assert!(add == 0 || add == (1u128 << 64));
                            if self.original {
                                original.as_bytes().to_vec()
                            } else {
                                let metadata = fs::metadata(self.root.join(path)).unwrap();
                                assert!(metadata.is_dir());
                                let number = if stat == "device" {
                                    metadata.dev()
                                } else {
                                    metadata.ino()
                                };
                                (u128::from(number) + add).to_string().into_bytes()
                            }
                        }
                    };
                    assert!(bytes.len() <= MAX_BYTES - raw.len());
                    raw.extend(bytes);
                }
                raw
            }
            "utf16le" => String::from_utf8(self.get(node.data.as_ref().unwrap()))
                .unwrap()
                .encode_utf16()
                .flat_map(u16::to_le_bytes)
                .collect(),
            "hash" => {
                let prefix = node.prefix.as_ref().unwrap();
                assert!(
                    [
                        "runtime-launch-control-v1:",
                        "runtime-launch-manifest-v1:",
                        "checkpoint-scope-v1:",
                        "checkpoint-snapshot-v1:"
                    ]
                    .contains(&prefix.as_str())
                );
                let data = self.get(node.data.as_ref().unwrap());
                let digest = if let Some(checkpoint) = &node.checkpoint {
                    let mut digest = Sha256::new();
                    for part in [
                        prefix.strip_suffix(':').unwrap().as_bytes(),
                        checkpoint.as_bytes(),
                        data.as_slice(),
                    ] {
                        digest.update((part.len() as u64).to_be_bytes());
                        digest.update(part);
                    }
                    format!("{:x}", digest.finalize())
                } else {
                    sha(&data)
                };
                format!("{prefix}{digest}").into_bytes()
            }
            _ => panic!("unknown captured expression"),
        };
        if self.original {
            assert_eq!(raw.len(), node.bytes);
            assert_eq!(sha(&raw), node.sha256);
        }
        self.active.remove(key);
        if raw.len() <= 65536 {
            self.cache.insert(key.to_owned(), raw.clone());
        }
        raw
    }
    fn path(&mut self, key: &str) -> PathBuf {
        PathBuf::from(OsString::from_vec(self.get(key)))
    }
}

struct Fixture {
    held: BTreeMap<PathBuf, File>,
    locks: Vec<File>,
}
impl Fixture {
    fn install(
        root: &Path,
        entries: &[Entry],
        evaluator: &mut Evaluator<'_>,
        hold_locks: bool,
        scratch: &Path,
    ) -> Self {
        fs::create_dir(root).unwrap();
        let mut fixture = Self {
            held: BTreeMap::new(),
            locks: Vec::new(),
        };
        for entry in entries.iter().filter(|entry| entry.kind == "directory") {
            let relative = relative_bytes(&entry.path);
            if relative != Path::new(".") {
                fs::create_dir(root.join(&relative)).unwrap();
            }
            fs::set_permissions(root.join(relative), fs::Permissions::from_mode(entry.mode))
                .unwrap();
        }
        for entry in entries.iter().filter(|entry| entry.kind != "directory") {
            let path = root.join(relative_bytes(&entry.path));
            let lock = hold_locks
                && matches!(
                    path.file_name().and_then(|name| name.to_str()),
                    Some(".workspace.lock" | ".runtime-transport.lock")
                );
            match entry.kind.as_str() {
                "file" => {
                    fs::write(&path, evaluator.get(entry.data.as_ref().unwrap())).unwrap();
                    if entry.mode & 0o444 == 0 {
                        fixture
                            .held
                            .insert(path.clone(), File::open(&path).unwrap());
                    }
                    if lock {
                        let file = OpenOptions::new()
                            .read(true)
                            .write(true)
                            .custom_flags(libc::O_NOFOLLOW)
                            .open(&path)
                            .unwrap();
                        assert_eq!(
                            unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) },
                            0
                        );
                        fixture.locks.push(file);
                    }
                }
                "symlink" => std::os::unix::fs::symlink(
                    OsString::from_vec(evaluator.get(entry.target.as_ref().unwrap())),
                    &path,
                )
                .unwrap(),
                "fifo" => {
                    if lock {
                        // Original Fixture still held the unlinked regular lock
                        // inode after replacing its name with a FIFO. Hold an
                        // unlinked regular descriptor here too, never open FIFO.
                        let file = tempfile::tempfile_in(scratch).unwrap();
                        assert_eq!(
                            unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) },
                            0
                        );
                        fixture.locks.push(file);
                    }
                    let name = CString::new(path.as_os_str().as_bytes()).unwrap();
                    assert_eq!(
                        unsafe { libc::mkfifo(name.as_ptr(), entry.mode as libc::mode_t) },
                        0
                    );
                }
                _ => unreachable!(),
            }
            if entry.kind != "symlink" {
                fs::set_permissions(&path, fs::Permissions::from_mode(entry.mode)).unwrap();
            }
        }
        for entry in entries.iter().rev() {
            let name = CString::new(
                root.join(relative_bytes(&entry.path))
                    .as_os_str()
                    .as_bytes(),
            )
            .unwrap();
            let times = [
                libc::timespec {
                    tv_sec: 0,
                    tv_nsec: libc::UTIME_OMIT,
                },
                libc::timespec {
                    tv_sec: (entry.mtime_ns / 1_000_000_000) as libc::time_t,
                    tv_nsec: (entry.mtime_ns % 1_000_000_000) as libc::c_long,
                },
            ];
            assert_eq!(
                unsafe {
                    libc::utimensat(
                        libc::AT_FDCWD,
                        name.as_ptr(),
                        times.as_ptr(),
                        libc::AT_SYMLINK_NOFOLLOW,
                    )
                },
                0
            );
        }
        fixture
    }
}

#[derive(Debug, PartialEq, Eq)]
struct Observed {
    mode: u32,
    device: u64,
    inode: u64,
    mtime: (i64, i64),
    size: u64,
    sha256: Option<String>,
    link: Option<OsString>,
    special: u64,
}
fn inventory(root: &Path, held: &BTreeMap<PathBuf, File>) -> BTreeMap<PathBuf, Observed> {
    fn visit(
        root: &Path,
        path: &Path,
        held: &BTreeMap<PathBuf, File>,
        entries: &mut BTreeMap<PathBuf, Observed>,
    ) {
        let metadata = fs::symlink_metadata(path).unwrap();
        let kind = metadata.file_type();
        let digest = if kind.is_file() {
            assert!(metadata.len() <= MAX_BYTES as u64);
            if let Some(file) = held.get(path) {
                let mut raw = vec![0; metadata.len() as usize];
                let mut at = 0;
                while at < raw.len() {
                    let count = file.read_at(&mut raw[at..], at as u64).unwrap();
                    assert_ne!(count, 0);
                    at += count;
                }
                Some(sha(&raw))
            } else {
                Some(sha(&fs::read(path).unwrap()))
            }
        } else {
            None
        };
        entries.insert(
            path.strip_prefix(root).unwrap().to_owned(),
            Observed {
                mode: metadata.mode(),
                device: metadata.dev(),
                inode: metadata.ino(),
                mtime: (metadata.mtime(), metadata.mtime_nsec()),
                size: metadata.len(),
                sha256: digest,
                link: kind
                    .is_symlink()
                    .then(|| fs::read_link(path).unwrap().into_os_string()),
                special: metadata.rdev(),
            },
        );
        if kind.is_dir() {
            for child in fs::read_dir(path).unwrap() {
                visit(root, &child.unwrap().path(), held, entries);
            }
        } else {
            assert!(kind.is_file() || kind.is_symlink() || kind.is_fifo());
        }
    }
    let mut entries = BTreeMap::new();
    visit(root, root, held, &mut entries);
    entries
}

struct OwnedChild(Option<Child>, bool);
impl Drop for OwnedChild {
    fn drop(&mut self) {
        if let Some(child) = self.0.as_mut() {
            if self.1 {
                unsafe { libc::kill(-(child.id() as libc::pid_t), libc::SIGKILL) };
            }
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}
fn wait(child: &mut OwnedChild, timeout: Duration) -> ExitStatus {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(status) = child.0.as_mut().unwrap().try_wait().unwrap() {
            return status;
        }
        assert!(
            Instant::now() < deadline,
            "bounded read-only process timeout"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}
fn output(file: &mut File) -> Vec<u8> {
    assert!(file.metadata().unwrap().len() <= MAX_BYTES as u64);
    file.seek(SeekFrom::Start(0)).unwrap();
    let mut raw = Vec::new();
    file.read_to_end(&mut raw).unwrap();
    raw
}
fn cli(
    family: &str,
    binary: &str,
    argv: &[OsString],
    cwd: &Path,
    home: &Path,
    scratch: &Path,
) -> (ExitStatus, Vec<u8>, Vec<u8>) {
    let mut stdout = tempfile::tempfile_in(scratch).unwrap();
    let mut stderr = tempfile::tempfile_in(scratch).unwrap();
    let mut command = Command::new(binary);
    command
        .args(argv)
        .current_dir(cwd)
        .env("HOME", home)
        .env("PATH", scratch.join("no-programs"))
        .env("PYTHONPATH", scratch.join("no-python"))
        .env(
            "COVEN_MULTIPLEXER",
            if family == "action" { "poison" } else { "" },
        )
        .env("TMPDIR", scratch)
        .stdout(Stdio::from(stdout.try_clone().unwrap()))
        .stderr(Stdio::from(stderr.try_clone().unwrap()));
    unsafe {
        command.pre_exec(|| {
            let limit = libc::rlimit {
                rlim_cur: MAX_BYTES as libc::rlim_t,
                rlim_max: MAX_BYTES as libc::rlim_t,
            };
            if libc::setrlimit(libc::RLIMIT_FSIZE, &limit) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child = OwnedChild(Some(command.spawn().unwrap()), false);
    let status = wait(&mut child, Duration::from_secs(15));
    child.0.take();
    (status, output(&mut stdout), output(&mut stderr))
}

fn normalize_ledger(value: Value) -> Value {
    Value::object(
        value
            .as_object()
            .unwrap()
            .entries()
            .iter()
            .map(|(key, value)| {
                let value = if key == "source_error" {
                    Value::String("diagnostic".into())
                } else if key == "projection" {
                    Value::object(
                        value
                            .as_object()
                            .unwrap()
                            .entries()
                            .iter()
                            .map(|(key, value)| {
                                (
                                    key.clone(),
                                    if key == "error" {
                                        Value::String("diagnostic".into())
                                    } else {
                                        value.clone()
                                    },
                                )
                            })
                            .collect(),
                    )
                    .unwrap()
                } else {
                    value.clone()
                };
                (key.clone(), value)
            })
            .collect(),
    )
    .unwrap()
}

fn resource_guards(case: &Case, workspace: &Path, evaluator: &mut Evaluator<'_>) {
    let mib = 1024 * 1024;
    match case.id.as_str() {
        "safe-ascii-output-expansion" => {
            assert!(
                fs::metadata(workspace.join("state/actions/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa.json"))
                    .unwrap()
                    .len()
                    < (8 * mib) as u64
            );
            assert!(evaluator.get(case.python_report.as_ref().unwrap()).len() > 32 * mib);
        }
        "unselected-terminal-ascii-fits" | "selected-terminal-ascii-duplication" => {
            assert!(
                fs::metadata(workspace.join("state/runtime-launch-control.json"))
                    .unwrap()
                    .len()
                    < (8 * mib) as u64
            );
            assert!(
                evaluator
                    .get(case.python_report_utf8.as_ref().unwrap())
                    .len()
                    < 32 * mib
            );
            assert!(
                evaluator
                    .get(case.guard_control_ascii.as_ref().unwrap())
                    .len()
                    < 32 * mib
            );
            assert!(
                evaluator
                    .get(case.guard_unselected_ascii.as_ref().unwrap())
                    .len()
                    < 32 * mib
            );
            let ascii = evaluator.get(case.python_report.as_ref().unwrap()).len();
            if case.id == "unselected-terminal-ascii-fits" {
                assert!(ascii < 32 * mib);
            } else {
                assert!(ascii > 32 * mib);
            }
        }
        id if id.starts_with("checkpoint-source-resource-") => {
            assert!(
                fs::metadata(
                    workspace
                        .join("checkpoints/runtime-launch-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa.md")
                )
                .unwrap()
                .len()
                    < mib as u64
            );
        }
        "ledger-083" => {
            let oversized: Vec<_> = case
                .tree
                .iter()
                .filter(|entry| entry.kind == "file")
                .map(|entry| relative_bytes(&entry.path))
                .filter(|path| {
                    path.extension()
                        .is_some_and(|extension| extension == "frame")
                })
                .filter(|path| fs::metadata(workspace.join(path)).unwrap().len() > (8 * mib) as u64)
                .collect();
            assert_eq!(oversized.len(), 1);
            assert_eq!(
                fs::metadata(workspace.join(&oversized[0])).unwrap().len(),
                (8 * mib + 1) as u64
            );
        }
        "ledger-084" => assert_eq!(
            fs::metadata(workspace.join("state/tasks.json"))
                .unwrap()
                .len(),
            (9 * mib) as u64
        ),
        _ => {}
    }
}

fn run(family: &str, binary: &str, run: &Path) {
    let corpus = Corpus::load(family);
    let mut counts = BTreeMap::<String, usize>::new();
    for (index, case) in corpus.cases.iter().enumerate() {
        if case.non_root_only && unsafe { libc::geteuid() } == 0 {
            println!(
                "{}: original geteuid != 0 platform gate (not executed as root)",
                case.id
            );
            continue;
        }
        println!("{}: {}", case.id, case.category);
        let temporary = tempfile::Builder::new()
            .prefix(&format!("case-{index:03}-"))
            .tempdir_in(run)
            .unwrap();
        let root = temporary.path().join("root");
        let text = root.to_str().unwrap();
        assert!(
            text.is_ascii() && !text.contains('"') && !text.contains('\\'),
            "expected-side root binding requires an ASCII cache path without JSON escapes"
        );
        let mut evaluator = Evaluator::new(&corpus, &root, false);
        let workspace = evaluator.path(&case.workspace);
        let fixture_root = if family == "action" {
            root.clone()
        } else {
            fs::create_dir(&root).unwrap();
            workspace.clone()
        };
        assert!(workspace.starts_with(&root));
        let fixture = Fixture::install(
            &fixture_root,
            &case.tree,
            &mut evaluator,
            family == "action",
            temporary.path(),
        );
        let cwd = evaluator.path(&case.cwd);
        assert!(cwd.starts_with(&root));
        let argv: Vec<_> = case
            .argv
            .iter()
            .map(|key| OsString::from_vec(evaluator.get(key)))
            .collect();
        let cli_expected = case.cli_expected.as_ref().map(|key| evaluator.get(key));
        let sdk_expected = case.sdk_expected.as_ref().map(|key| evaluator.get(key));
        let sdk_view = case.sdk.as_ref().map(|view| {
            (
                view.revision.clone(),
                evaluator.get(&view.tasks),
                evaluator.get(&view.projection),
            )
        });
        resource_guards(case, &workspace, &mut evaluator);
        let before = inventory(&root, &fixture.held);
        if let Some(expected) = sdk_expected {
            let actual = coven::actions::inspect(&workspace, case.action_id.as_ref().unwrap())
                .unwrap_or_else(|error| panic!("{}: {error}", case.id));
            exact(
                &actual.compact().unwrap(),
                &expected,
                &format!("{} SDK report", case.id),
            );
        } else if family == "ledger" {
            let actual = coven::ledger::read(&workspace);
            match case.sdk_policy.as_deref().unwrap() {
                "refusal" => assert!(
                    actual.is_err(),
                    "{}: corrupt/native-profile history returned authority",
                    case.id
                ),
                "absent" => assert!(
                    actual.unwrap().is_none(),
                    "{}: absent/pending is not authority",
                    case.id
                ),
                "view" => {
                    let actual = actual
                        .unwrap_or_else(|error| panic!("{}: {error}", case.id))
                        .unwrap();
                    let (revision, tasks, projection) = sdk_view.as_ref().unwrap();
                    assert_eq!(
                        actual.revision(),
                        revision.as_str(),
                        "{} SDK revision",
                        case.id
                    );
                    exact(
                        &actual.tasks().canonical().unwrap(),
                        tasks,
                        &format!("{} SDK tasks", case.id),
                    );
                    exact(
                        &actual.projection_bytes().unwrap(),
                        projection,
                        &format!("{} SDK projection", case.id),
                    );
                }
                _ => panic!("unknown historical SDK policy"),
            }
        }
        assert_eq!(
            inventory(&root, &fixture.held),
            before,
            "{}: SDK namespace/bytes/mode/inode/mtime effect",
            case.id
        );
        let (status, stdout, stderr) = cli(family, binary, &argv, &cwd, &root, temporary.path());
        if let Some(code) = case.exit_status {
            assert_eq!(
                status.code(),
                Some(code),
                "{}: {}",
                case.id,
                String::from_utf8_lossy(&stderr)
            );
        } else {
            assert!(!status.success(), "{}: refusal accepted", case.id);
        }
        if family == "action" {
            if let Some(expected) = cli_expected {
                assert!(
                    status.success() && stderr.is_empty() && stdout.is_ascii(),
                    "{}: action presentation contract",
                    case.id
                );
                exact(&stdout, &expected, &format!("{} CLI report", case.id));
            } else {
                assert!(stdout.is_empty(), "{}: refusal emitted stdout", case.id);
                if let Some(code) = &case.native_error {
                    exact(&stderr, format!("[ERROR] {code}\n").as_bytes(), &case.id);
                }
                if let Some(needle) = &case.stderr_contains {
                    assert!(
                        String::from_utf8_lossy(&stderr).contains(needle),
                        "{}: parser diagnostic",
                        case.id
                    );
                }
            }
        } else {
            if let Some(expected) = cli_expected {
                let actual = normalize_ledger(values::parse(&stdout, Profile::Authority).unwrap());
                exact(
                    &actual.canonical().unwrap(),
                    &expected,
                    &format!("{} normalized CLI report", case.id),
                );
            }
            if case.require_empty_stdout {
                assert!(stdout.is_empty(), "{}: pending refusal stdout", case.id);
            }
        }
        assert_eq!(
            inventory(&root, &fixture.held),
            before,
            "{}: CLI namespace/bytes/mode/inode/mtime effect",
            case.id
        );
        *counts.entry(case.category.clone()).or_default() += 1;
        drop(fixture);
    }
    let mut expected = corpus.counts.clone();
    if family == "action" && unsafe { libc::geteuid() } == 0 {
        *expected.get_mut("parity").unwrap() -= 2;
    }
    assert_eq!(counts, expected);
    println!(
        "{family}: {} executed original cases, {counts:?}",
        counts.values().sum::<usize>()
    );
}

fn disk_tempdir() -> tempfile::TempDir {
    let base = PathBuf::from(std::env::var_os("HOME").unwrap())
        .join(".cache/agent-test-runs")
        .canonicalize()
        .unwrap();
    assert!(!base.starts_with("/tmp") && !base.starts_with("/dev/shm"));
    #[cfg(target_os = "linux")]
    {
        let name = CString::new(base.as_os_str().as_bytes()).unwrap();
        let mut information = std::mem::MaybeUninit::<libc::statfs>::uninit();
        assert_eq!(
            unsafe { libc::statfs(name.as_ptr(), information.as_mut_ptr()) },
            0
        );
        let information = unsafe { information.assume_init() };
        assert_ne!(information.f_type, libc::TMPFS_MAGIC);
        assert!(u128::from(information.f_bavail) * information.f_bsize as u128 > 256 * 1024 * 1024);
    }
    tempfile::Builder::new()
        .prefix("integration-authority-readonly-")
        .tempdir_in(base)
        .unwrap()
}

pub fn parent(family: &str, binary: &str, test: &str) {
    if let Some(root) = std::env::var_os(CHILD_ROOT) {
        run(family, binary, Path::new(&root));
        return;
    }
    let temporary = disk_tempdir();
    let mut stdout = tempfile::tempfile_in(temporary.path()).unwrap();
    let mut stderr = tempfile::tempfile_in(temporary.path()).unwrap();
    let mut child = OwnedChild(
        Some(
            Command::new(std::env::current_exe().unwrap())
                .args(["--exact", test, "--nocapture", "--test-threads=1"])
                .env(CHILD_ROOT, temporary.path())
                .env("TMPDIR", temporary.path())
                .env("PATH", temporary.path().join("no-programs"))
                .env("PYTHONPATH", temporary.path().join("no-python"))
                .process_group(0)
                .stdout(Stdio::from(stdout.try_clone().unwrap()))
                .stderr(Stdio::from(stderr.try_clone().unwrap()))
                .spawn()
                .unwrap(),
        ),
        true,
    );
    let status = wait(&mut child, Duration::from_secs(240));
    drop(child); // Stop/reap every owned descendant before fixture teardown.
    let out = output(&mut stdout);
    let err = output(&mut stderr);
    print!("{}", String::from_utf8_lossy(&out));
    assert!(
        status.success(),
        "{family} native corpus child failed: {}",
        String::from_utf8_lossy(&err)
    );
}
