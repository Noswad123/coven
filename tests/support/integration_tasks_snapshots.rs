//! All 43 original snapshot CLI cases, plus independent uncounted profile guards.
//! Python is optional capture tooling only, never part of the test execution.
use base64::{Engine, engine::general_purpose::STANDARD};
use coven::values::{self, Profile};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::CString,
    fs::{self, Permissions},
    io::{Read, Seek, SeekFrom},
    os::unix::{
        ffi::OsStrExt, fs::MetadataExt, fs::PermissionsExt, fs::symlink, process::CommandExt,
    },
    path::{Component, Path, PathBuf},
    process::{Child, Command, ExitStatus},
    time::{Duration, Instant},
};

const PIN: &str = "a6ab8bfa27a069e21bb6126c1a40f453b5dae252";
const RAW: &[u8] = include_bytes!("../retirement/fixtures/integration_tasks_snapshots.json");
const PROOF: &[u8] =
    include_bytes!("../retirement/fixtures/integration_tasks_snapshots_provenance.json");
const PROOF_SHA: &str = "8c78d582954b2676a663e99bd5fc222a0b961d647ea7e48f57e13311555dde61";
const LABELS: &[&str] = &[
    "missing",
    "empty",
    "whitespace-crlf",
    "extensions-absent-owner",
    "extensions-null-owner",
    "extensions-unknown-owner",
    "extensions-notes-clock",
    "duplicate-object-keys",
    "case-sensitive-ids",
    "duplicate-task-ids",
    "object-root",
    "null-root",
    "boolean-title",
    "boolean-owner",
    "null-notes",
    "space-id",
    "empty-bytes",
    "truncated-json",
    "invalid-utf8",
    "bom",
    "nonfinite-extension",
    "surrogate-extension",
    "invalid-team",
    "duplicate-roster-alias",
    "boolean-version",
    "invalid-multiplexer",
    "invalid-command-type",
    "broken-toml",
    "null-agents",
    "invalid-lead",
    "invalid-checkpoint-utf8",
    "invalid-checkpoint-id",
    "exact-scalar-id-owner",
    "tool-free",
    "home-expansion",
    "empty-root",
    "named-user-refusal",
    "marker-before-fifo",
    "pending-before-fifo",
    "runtime-before-fifo",
    "actions-before-fifo",
    "dangling-marker",
    "ledger-over-stale-projection",
];
const GUARDS: &[(&str, Option<&str>)] = &[
    ("input-limit", None),
    ("input-over-limit", Some("handoff_size_limit")),
    ("integer-limit", None),
    ("integer-over-limit", Some("unsupported_integer_profile")),
    ("depth-over-limit", Some("unsupported_json_depth_profile")),
    ("string-over-limit", Some("unsupported_json_string_profile")),
    ("array-over-limit", Some("unsupported_json_array_profile")),
    (
        "members-over-limit",
        Some("unsupported_json_object_profile"),
    ),
    ("nodes-over-limit", Some("unsupported_json_node_profile")),
    (
        "number-over-limit",
        Some("unsupported_number_token_profile"),
    ),
];

#[derive(Deserialize)]
struct Corpus {
    schema_version: u32,
    historical_commit: String,
    captured_root: String,
    cases: Vec<Row>,
    guards: Vec<Guard>,
    trees: BTreeMap<String, String>,
    blobs: BTreeMap<String, Blob>,
    invocations: Vec<Invocation>,
    original_stdout: String,
    original_stdout_sha256: String,
}
#[derive(Deserialize)]
struct Row {
    id: String,
    scenario: String,
    category: String,
    original_line: usize,
    input: String,
    output: String,
    workspace: String,
    cwd: String,
    home: Option<String>,
    clean_path: bool,
    python: Option<Streams>,
    native_error: Option<String>,
}
#[derive(Deserialize)]
struct Guard {
    id: String,
    input: String,
    output: String,
    workspace: String,
    python: Streams,
    native_error: Option<String>,
}
#[derive(Deserialize)]
struct Invocation {
    args: Vec<String>,
    input: String,
    output: String,
    result: Streams,
}
#[derive(Deserialize)]
struct Streams {
    code: i32,
    stdout: String,
    stderr: String,
    canonical: Option<String>,
}
#[derive(Deserialize)]
struct Blob {
    length: usize,
    parts: Vec<Part>,
    root_slots: Vec<usize>,
}
#[derive(Deserialize)]
#[serde(untagged)]
enum Part {
    Literal { literal: String },
    Repeat { repeat: String, count: usize },
}
#[derive(Deserialize)]
struct Entry {
    path: PathBuf,
    mode: u32,
    mtime_ns: i64,
    kind: String,
    blob: Option<String>,
    target: Option<String>,
}

fn sha(raw: &[u8]) -> String {
    format!("{:x}", Sha256::digest(raw))
}

fn relative(path: &Path) {
    assert!(!path.as_os_str().is_empty());
    assert!(
        path == Path::new(".")
            || path
                .components()
                .all(|part| matches!(part, Component::Normal(_)))
    );
}

fn tempdir() -> tempfile::TempDir {
    let base = std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").unwrap()).join(".cache"))
        .join("agent-test-runs")
        .canonicalize()
        .expect("parent gate requires disk-backed agent-test-runs cache");
    assert!(!base.starts_with("/tmp") && !base.starts_with("/dev/shm"));
    #[cfg(target_os = "linux")]
    {
        let path = CString::new(base.as_os_str().as_bytes()).unwrap();
        let mut info = std::mem::MaybeUninit::<libc::statfs>::uninit();
        assert_eq!(unsafe { libc::statfs(path.as_ptr(), info.as_mut_ptr()) }, 0);
        let info = unsafe { info.assume_init() };
        assert_ne!(info.f_type, libc::TMPFS_MAGIC);
        assert_ne!(info.f_type as u32, 0x8584_58f6);
        assert!(u128::from(info.f_bavail) * info.f_bsize as u128 > 128 * 1024 * 1024);
    }
    tempfile::Builder::new()
        .prefix("integration-tasks-snapshots-")
        .tempdir_in(base)
        .unwrap()
}

impl Corpus {
    fn load() -> Self {
        assert_eq!(sha(PROOF), PROOF_SHA);
        let proof: serde_json::Value = serde_json::from_slice(PROOF).unwrap();
        assert_eq!(proof["historical_commit"], PIN);
        assert_eq!(proof["corpus_sha256"], sha(RAW));
        assert_eq!(
            proof["capture_tool_sha256"],
            sha(include_bytes!(
                "../../tools/freeze_integration_task_snapshots.py"
            ))
        );
        assert_eq!(proof["native_goldens"], false);
        assert_eq!(proof["repeat_equivalent"], true);
        assert_eq!(proof["selected_runtime"], "herdr");
        assert_eq!(
            proof["category_counts"],
            serde_json::json!({
                "snapshot": 23, "preflight": 10, "tool-free": 1,
                "root-expansion": 3, "authority-precedence": 5, "active-ledger": 1
            })
        );
        let sources = proof["source_sha256"].as_object().unwrap();
        assert_eq!(
            sources
                .keys()
                .filter(|path| path.starts_with("runner/"))
                .count(),
            25
        );
        assert_eq!(
            sources["tests/_task_snapshot_parity.py"],
            "69f5678582ed06f4faa1f13b1681ec441ddba4d4740e3659730618ced2fa2483"
        );
        assert_eq!(
            sources["tests/task_snapshots.rs"],
            "0c4e12b02fbc5024d8d4af6296bee4a4d5a3cf00ec9bbb8bd2895becdae97911"
        );
        assert!(sources.keys().any(|path| path.starts_with("src/tasks")));
        let corpus: Self = serde_json::from_slice(RAW).unwrap();
        assert_eq!(corpus.schema_version, 1);
        assert_eq!(corpus.historical_commit, PIN);
        assert_eq!(corpus.cases.len(), 43);
        assert_eq!(corpus.guards.len(), GUARDS.len());
        assert_eq!(
            proof["scenario_manifest"],
            serde_json::Value::Array(
                corpus
                    .cases
                    .iter()
                    .map(
                        |row| serde_json::json!({"id": row.id, "scenario": row.scenario,
                "category": row.category, "original_line": row.original_line})
                    )
                    .collect()
            )
        );
        assert_eq!(
            proof["uncounted_profile_guards"],
            serde_json::Value::Array(
                corpus
                    .guards
                    .iter()
                    .map(|row| serde_json::json!({"id": row.id, "native_error": row.native_error}))
                    .collect()
            )
        );
        assert_eq!(
            sha(corpus.original_stdout.as_bytes()),
            corpus.original_stdout_sha256
        );
        assert_eq!(
            corpus.original_stdout,
            "{\"snapshot_cli_cases\": 43, \"native_writes_enabled\": false}\n"
        );
        for (id, blob) in &corpus.blobs {
            let raw = corpus.blob(id);
            let needle = corpus.captured_root.as_bytes();
            let slots: Vec<_> = raw
                .windows(needle.len())
                .enumerate()
                .filter_map(|(at, bytes)| (bytes == needle).then_some(at))
                .collect();
            assert_eq!(slots, blob.root_slots, "complete original root slot guard");
        }
        for (id, tree) in &corpus.trees {
            assert_eq!(sha(tree.as_bytes()), *id);
            let entries: Vec<Entry> = serde_json::from_str(tree).unwrap();
            let mut paths = BTreeSet::new();
            for entry in entries {
                relative(&entry.path);
                assert!(paths.insert(entry.path));
                assert_eq!(entry.mode & !0o7777, 0);
                assert!(entry.mtime_ns > 0);
                if let Some(blob) = entry.blob {
                    assert!(corpus.blobs.contains_key(&blob));
                }
            }
        }
        for (index, row) in corpus.cases.iter().enumerate() {
            assert_eq!(row.id, format!("snapshot-{:02}", index + 1));
            assert_eq!(row.scenario, LABELS[index]);
            let category = match index + 1 {
                1..=22 | 33 => "snapshot",
                23..=32 => "preflight",
                34 => "tool-free",
                35..=37 => "root-expansion",
                38..=42 => "authority-precedence",
                43 => "active-ledger",
                _ => unreachable!(),
            };
            assert_eq!(row.category, category);
            assert!((63..=145).contains(&row.original_line));
            assert_eq!(row.input, row.output);
            assert!(corpus.trees.contains_key(&row.input));
            let expected_code = match index + 1 {
                21 | 22 => Some("profile_refusal"),
                37 => Some("unsupported_named_user_expansion"),
                38 => Some("invalid_compat_json"),
                39..=41 => Some("unsupported_native_authority"),
                42 => Some("unsafe_archive_path"),
                _ => None,
            };
            assert_eq!(row.native_error.as_deref(), expected_code);
            if let Some(streams) = &row.python {
                corpus.verify_streams(streams);
                let success = matches!(index + 1, 1..=9 | 21..=22 | 33..=36 | 43);
                assert_eq!(streams.code == 0, success, "{} historical status", row.id);
            } else {
                assert!(matches!(index + 1, 37..=42));
            }
        }
        for (row, (id, code)) in corpus.guards.iter().zip(GUARDS) {
            assert_eq!(row.id, *id);
            assert_eq!(row.native_error.as_deref(), *code);
            assert_eq!(row.input, row.output);
            corpus.verify_streams(&row.python);
        }
        // Preserve the original setup/import guards, with all Python streams and
        // both filesystem headers independently captured, not native goldens.
        assert_eq!(
            corpus
                .invocations
                .iter()
                .filter(|call| call.args[0] == "init")
                .count(),
            3
        );
        assert_eq!(
            corpus
                .invocations
                .iter()
                .filter(|call| call.args[0] == "state")
                .count(),
            1
        );
        for call in &corpus.invocations {
            corpus.verify_streams(&call.result);
            assert!(corpus.trees.contains_key(&call.input));
            assert!(corpus.trees.contains_key(&call.output));
            if call.args[0] == "init" || call.args[0] == "state" {
                assert_eq!(call.result.code, 0);
                assert_ne!(call.input, call.output);
            } else {
                assert_eq!(call.input, call.output);
            }
        }
        corpus
    }

    fn verify_streams(&self, value: &Streams) {
        assert!(self.blobs.contains_key(&value.stdout));
        assert!(self.blobs.contains_key(&value.stderr));
        if let Some(canonical) = &value.canonical {
            assert!(self.blobs.contains_key(canonical));
        }
    }

    fn blob(&self, id: &str) -> Vec<u8> {
        let recipe = &self.blobs[id];
        assert!(recipe.length <= 32 * 1024 * 1024);
        let mut raw = Vec::with_capacity(recipe.length);
        for part in &recipe.parts {
            match part {
                Part::Literal { literal } => raw.extend(STANDARD.decode(literal).unwrap()),
                Part::Repeat { repeat, count } => {
                    let unit = STANDARD.decode(repeat).unwrap();
                    assert!(!unit.is_empty());
                    assert!(unit.len().checked_mul(*count).unwrap() <= recipe.length);
                    for _ in 0..*count {
                        raw.extend_from_slice(&unit);
                    }
                }
            }
            assert!(raw.len() <= recipe.length);
        }
        assert_eq!(raw.len(), recipe.length);
        assert_eq!(sha(&raw), id);
        raw
    }

    fn bound_blob(&self, id: &str, root: &Path) -> Vec<u8> {
        let raw = self.blob(id);
        let mut bound = Vec::new();
        let mut end = 0;
        for &at in &self.blobs[id].root_slots {
            assert!(at >= end);
            assert_eq!(
                &raw[at..at + self.captured_root.len()],
                self.captured_root.as_bytes()
            );
            bound.extend_from_slice(&raw[end..at]);
            bound.extend_from_slice(root.as_os_str().as_bytes());
            end = at + self.captured_root.len();
        }
        bound.extend_from_slice(&raw[end..]);
        bound
    }

    fn argument(&self, text: &str, root: &Path) -> PathBuf {
        if text == self.captured_root {
            return root.to_owned();
        }
        if let Some(suffix) = text.strip_prefix(&(self.captured_root.clone() + "/")) {
            relative(Path::new(suffix));
            return root.join(suffix);
        }
        assert!(matches!(text, "" | "~/real" | "~unsupported-user/real"));
        PathBuf::from(text)
    }

    fn install(&self, id: &str, root: &Path) {
        fs::create_dir(root).unwrap();
        let entries: Vec<Entry> = serde_json::from_str(&self.trees[id]).unwrap();
        for entry in &entries {
            relative(&entry.path);
            let target = root.join(&entry.path);
            if entry.path == Path::new(".") {
                assert_eq!(entry.kind, "directory");
                fs::set_permissions(root, Permissions::from_mode(entry.mode)).unwrap();
                continue;
            }
            assert!(
                fs::symlink_metadata(target.parent().unwrap())
                    .unwrap()
                    .is_dir()
            );
            match entry.kind.as_str() {
                "directory" => fs::create_dir(&target).unwrap(),
                "file" => {
                    fs::write(&target, self.bound_blob(entry.blob.as_ref().unwrap(), root)).unwrap()
                }
                "symlink" => {
                    let original = entry.target.as_ref().unwrap();
                    let destination = original
                        .strip_prefix("__TASK_SNAPSHOTS_ROOT__/")
                        .map(|suffix| {
                            relative(Path::new(suffix));
                            root.join(suffix)
                        })
                        .unwrap_or_else(|| PathBuf::from(original));
                    symlink(destination, &target).unwrap();
                }
                "fifo" => {
                    let name = CString::new(target.as_os_str().as_bytes()).unwrap();
                    assert_eq!(
                        unsafe { libc::mkfifo(name.as_ptr(), entry.mode as libc::mode_t) },
                        0
                    );
                }
                kind => panic!("unknown historical node {kind}"),
            }
            if entry.kind != "symlink" {
                fs::set_permissions(&target, Permissions::from_mode(entry.mode)).unwrap();
            }
        }
        // Restore exact historical mtimes after all directory children exist.
        for entry in entries.iter().rev() {
            let name = CString::new(root.join(&entry.path).as_os_str().as_bytes()).unwrap();
            let time = libc::timespec {
                tv_sec: (entry.mtime_ns / 1_000_000_000) as _,
                tv_nsec: (entry.mtime_ns % 1_000_000_000) as _,
            };
            assert_eq!(
                unsafe {
                    libc::utimensat(
                        libc::AT_FDCWD,
                        name.as_ptr(),
                        [time, time].as_ptr(),
                        libc::AT_SYMLINK_NOFOLLOW,
                    )
                },
                0
            );
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
struct Node {
    mode: u32,
    device: u64,
    inode: u64,
    links: u64,
    uid: u32,
    gid: u32,
    mtime: (i64, i64),
    bytes: Vec<u8>,
}

fn snapshot(root: &Path) -> BTreeMap<PathBuf, Node> {
    fn visit(root: &Path, path: &Path, result: &mut BTreeMap<PathBuf, Node>) {
        let info = fs::symlink_metadata(path).unwrap();
        let bytes = if info.file_type().is_symlink() {
            fs::read_link(path).unwrap().as_os_str().as_bytes().to_vec()
        } else if info.is_file() {
            fs::read(path).unwrap()
        } else {
            assert!(info.is_dir() || info.mode() & libc::S_IFMT as u32 == libc::S_IFIFO as u32);
            Vec::new()
        };
        result.insert(
            path.strip_prefix(root).unwrap().to_owned(),
            Node {
                mode: info.mode(),
                device: info.dev(),
                inode: info.ino(),
                links: info.nlink(),
                uid: info.uid(),
                gid: info.gid(),
                mtime: (info.mtime(), info.mtime_nsec()),
                bytes,
            },
        );
        if info.is_dir() {
            for child in fs::read_dir(path).unwrap() {
                visit(root, &child.unwrap().path(), result);
            }
        }
    }
    let mut result = BTreeMap::new();
    visit(root, root, &mut result);
    result
}

struct OwnedChild(Option<Child>);
impl Drop for OwnedChild {
    fn drop(&mut self) {
        if let Some(child) = self.0.as_mut() {
            unsafe {
                libc::kill(-(child.id() as i32), libc::SIGKILL);
            }
            child.wait().expect("reap timed-out snapshot CLI");
        }
    }
}

fn invoke(
    binary: &str,
    root: &Path,
    workspace: &Path,
    cwd: &Path,
    home: &Path,
    clean_path: bool,
) -> (ExitStatus, Vec<u8>, Vec<u8>) {
    let owner = root.parent().unwrap();
    let mut stdout = tempfile::tempfile_in(owner).unwrap();
    let mut stderr = tempfile::tempfile_in(owner).unwrap();
    let mut command = Command::new(binary);
    command
        .args(["task", "list"])
        .arg(workspace)
        .arg("--json")
        .current_dir(cwd)
        .env_clear()
        .env(
            "PATH",
            if clean_path {
                owner.join("no-tools")
            } else {
                PathBuf::from("/usr/bin")
            },
        )
        .env("HOME", home)
        .env("TMPDIR", owner)
        .env("LANG", "C.UTF-8")
        .env("LC_ALL", "C.UTF-8")
        .env("COVEN_MULTIPLEXER", "")
        .stdin(std::process::Stdio::null())
        .stdout(stdout.try_clone().unwrap())
        .stderr(stderr.try_clone().unwrap())
        .process_group(0);
    let mut child = OwnedChild(Some(command.spawn().unwrap()));
    let deadline = Instant::now() + Duration::from_secs(5);
    let status = loop {
        if let Some(status) = child.0.as_mut().unwrap().try_wait().unwrap() {
            break status;
        }
        assert!(
            Instant::now() < deadline,
            "snapshot CLI timed out; authority must precede FIFO reads"
        );
        std::thread::sleep(Duration::from_millis(5));
    };
    drop(child.0.take());
    let mut out = Vec::new();
    let mut err = Vec::new();
    stdout.seek(SeekFrom::Start(0)).unwrap();
    stderr.seek(SeekFrom::Start(0)).unwrap();
    stdout
        .take(32 * 1024 * 1024 + 1)
        .read_to_end(&mut out)
        .unwrap();
    stderr.take(1024 * 1024 + 1).read_to_end(&mut err).unwrap();
    assert!(out.len() <= 32 * 1024 * 1024 && err.len() <= 1024 * 1024);
    (status, out, err)
}

fn check(
    corpus: &Corpus,
    python: Option<&Streams>,
    refusal: Option<&str>,
    root: &Path,
    actual: (ExitStatus, Vec<u8>, Vec<u8>),
    id: &str,
) {
    let (status, out, err) = actual;
    if let Some(code) = refusal {
        assert_eq!(
            status.code(),
            Some(1),
            "{id}: {}",
            String::from_utf8_lossy(&err)
        );
        assert!(out.is_empty(), "{id} refusal stdout");
        if code != "profile_refusal" {
            assert!(
                String::from_utf8_lossy(&err).contains(code),
                "{id}: {}",
                String::from_utf8_lossy(&err)
            );
        }
    } else {
        let expected = python.unwrap();
        assert_eq!(
            status.success(),
            expected.code == 0,
            "{id}: {}",
            String::from_utf8_lossy(&err)
        );
        if expected.code == 0 {
            assert!(err.is_empty(), "{id}: {}", String::from_utf8_lossy(&err));
            let canonical = values::parse(&out, Profile::LegacySnapshot)
                .unwrap()
                .canonical()
                .unwrap();
            // Historical Python canonical bytes are the expected side. In
            // particular, never round authority integers through serde/f64.
            assert_eq!(
                canonical,
                corpus.bound_blob(expected.canonical.as_ref().unwrap(), root),
                "{id}"
            );
        } else {
            assert!(out.is_empty(), "{id} invalid input stdout");
            assert!(!err.is_empty(), "{id} invalid input diagnostic");
        }
    }
}

pub fn run(binary: &str) {
    let corpus = Corpus::load();
    let owner = tempdir();
    for row in &corpus.cases {
        let root = owner.path().join(&row.id);
        corpus.install(&row.input, &root);
        let workspace = corpus.argument(&row.workspace, &root);
        let cwd = corpus.argument(&row.cwd, &root);
        let home = row
            .home
            .as_deref()
            .filter(|home| home.starts_with(&corpus.captured_root))
            .map(|home| corpus.argument(home, &root))
            .unwrap_or_else(|| root.clone());
        let before = snapshot(&root);
        let actual = invoke(binary, &root, &workspace, &cwd, &home, row.clean_path);
        check(
            &corpus,
            row.python.as_ref(),
            row.native_error.as_deref(),
            &root,
            actual,
            &row.id,
        );
        assert_eq!(snapshot(&root), before, "{} must not write", row.id);
        fs::remove_dir_all(root).unwrap();
    }
    for guard in &corpus.guards {
        let root = owner.path().join(&guard.id);
        corpus.install(&guard.input, &root);
        let workspace = corpus.argument(&guard.workspace, &root);
        let before = snapshot(&root);
        let actual = invoke(binary, &root, &workspace, &root, &root, true);
        check(
            &corpus,
            Some(&guard.python),
            guard.native_error.as_deref(),
            &root,
            actual,
            &guard.id,
        );
        assert_eq!(
            snapshot(&root),
            before,
            "{} profile must not write",
            guard.id
        );
        fs::remove_dir_all(root).unwrap();
    }
    println!(
        "{{\"snapshot_cli_cases\":43,\"uncounted_profile_guards\":10,\"native_writes_enabled\":false}}"
    );
}
