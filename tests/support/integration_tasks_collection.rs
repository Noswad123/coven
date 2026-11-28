//! Complete 16-case POSIX replacement for the pinned _collection_parity parent.
//! Python interoperability is explicitly historical-only. The current peer uses
//! libc flock and OS hard-link CAS, not Coven's lock or publication functions.
//! Historical full-file inputs/results are captured independently, not native
//! goldens. Races and their created/existing dispositions are never captured.
use super::integration_tasks_process::{Probe, announce, independent_lock, tempdir};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::Deserialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::CString,
    fs::{self, File, OpenOptions},
    io::{self, Write},
    os::unix::{
        ffi::OsStrExt,
        fs::{MetadataExt, OpenOptionsExt, PermissionsExt, symlink},
        process::CommandExt,
    },
    path::{Component, Path, PathBuf},
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

const CORPUS: &[u8] = include_bytes!("../retirement/fixtures/integration_tasks_collection.json");
const PROVENANCE: &[u8] =
    include_bytes!("../retirement/fixtures/integration_tasks_collection_provenance.json");
const CORPUS_SHA: &str = "7284929aa388931a375c9d53d57858299011edbf889f4be1917a89e90a14ca65";
const PROVENANCE_SHA: &str = "8bc28a4687349b8ee18b394f91152576974e632476e2914388f09cecdf6ecd5e";
const PIN: &str = "a6ab8bfa27a069e21bb6126c1a40f453b5dae252";
const IDS: [&str; 16] = [
    "native-first",
    "python-first",
    "competing",
    "active-ledger",
    "fifo-controls",
    "prepared",
    "reject-hash",
    "reject-stale",
    "reject-owner",
    "reject-roster",
    "reject-duplicate-source",
    "reject-pending",
    "reject-corrupt-ledger",
    "reject-symlink-output",
    "reject-capacity",
    "unsupported-native-context-profile",
];

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Corpus {
    schema_version: u32,
    historical_commit: String,
    captured_root: String,
    cases: Vec<Row>,
    blobs: BTreeMap<String, String>,
    original_summary: Value,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Row {
    id: String,
    workspace: String,
    source: String,
    digest: String,
    revision: String,
    input: Vec<Entry>,
    output: Vec<Entry>,
    native_input: Vec<Entry>,
    reference: Streams,
    native_code: i32,
    native_error: Option<String>,
    archive: Option<String>,
    replay: Option<Value>,
    inspect: Option<Value>,
    validation: Option<Value>,
    assignment_refusal: Option<Streams>,
}

#[derive(Deserialize, PartialEq, Debug)]
#[serde(deny_unknown_fields)]
struct Entry {
    path: String,
    mode: u32,
    kind: String,
    blob: Option<String>,
    target: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Streams {
    code: i32,
    stdout: String,
    stderr: String,
    stdout_sha256: String,
    stderr_sha256: String,
}

fn sha(raw: &[u8]) -> String {
    format!("{:x}", Sha256::digest(raw))
}

fn blob(corpus: &Corpus, key: &str) -> Vec<u8> {
    let raw = STANDARD.decode(&corpus.blobs[key]).unwrap();
    assert_eq!(STANDARD.encode(&raw), corpus.blobs[key]);
    assert_eq!(sha(&raw), key);
    raw
}

fn once(raw: &str, old: &str, new: &str) -> String {
    assert_eq!(
        raw.matches(old).count(),
        1,
        "ambiguous expected metadata slot"
    );
    raw.replacen(old, new, 1)
}

struct Expected {
    old_id: String,
    id: String,
    bytes: Vec<u8>,
}

fn expected(corpus: &Corpus, row: &Row, root: &Path) -> Option<Expected> {
    let raw = blob(corpus, row.archive.as_ref()?);
    let value: Value = serde_json::from_slice(&raw).unwrap();
    assert_eq!(value["payload"]["workspace_at_collection"], row.workspace);
    assert_eq!(value["payload"]["handoff_sha256"], row.digest);
    assert_eq!(value["payload"]["task_binding"]["revision"], row.revision);
    assert_eq!(
        value["payload"]["handoff_json"]
            .as_str()
            .unwrap()
            .as_bytes(),
        blob(corpus, &row.source)
    );
    let old_id = value["collection_id"].as_str().unwrap().to_owned();
    let raw = String::from_utf8(raw).unwrap();
    // Hash the captured protocol slice, not a production encoder and not any
    // observed native digest. Only the one structurally checked root string binds.
    let payload = raw.split_once("\"payload\":").unwrap().1;
    let payload = payload.strip_suffix(",\"schema_version\":1}\n").unwrap();
    let mut domain = b"coven.handoff-collection.v1\0".to_vec();
    domain.extend_from_slice(payload.as_bytes());
    assert_eq!(sha(&domain), old_id);
    let old_slot = format!(
        "\"workspace_at_collection\":{}",
        serde_json::to_string(&row.workspace).unwrap()
    );
    let new_slot = format!(
        "\"workspace_at_collection\":{}",
        serde_json::to_string(root.to_str().unwrap()).unwrap()
    );
    let payload = once(payload, &old_slot, &new_slot);
    let mut domain = b"coven.handoff-collection.v1\0".to_vec();
    domain.extend_from_slice(payload.as_bytes());
    let id = sha(&domain);
    let raw = once(&raw, &old_slot, &new_slot);
    let raw = once(
        &raw,
        &format!("\"collection_id\":\"{old_id}\""),
        &format!("\"collection_id\":\"{id}\""),
    );
    Some(Expected {
        old_id,
        id,
        bytes: raw.into_bytes(),
    })
}

fn bind_report(mut value: Value, row: &Row, root: &Path, expected: &Expected) -> Value {
    assert_eq!(value["collection_id"], expected.old_id);
    assert_eq!(
        value["artifact_path"],
        format!("{}/output/handoffs/{}.json", row.workspace, expected.old_id)
    );
    value["collection_id"] = expected.id.clone().into();
    value["artifact_path"] = root
        .join(format!("output/handoffs/{}.json", expected.id))
        .to_str()
        .unwrap()
        .into();
    if let Some(workspace) = value.get_mut("workspace_at_collection") {
        assert_eq!(*workspace, row.workspace);
        *workspace = root.to_str().unwrap().into();
    }
    value
}

fn relative(path: &str) -> &Path {
    let path = Path::new(path);
    assert!(
        path.components()
            .all(|c| matches!(c, Component::Normal(_) | Component::CurDir))
    );
    path
}

fn at<T>(path: &Path, operation: &str, result: io::Result<T>) -> T {
    result.unwrap_or_else(|error| panic!("{operation} {}: {error}", path.display()))
}

fn read(path: impl AsRef<Path>) -> Vec<u8> {
    let path = path.as_ref();
    at(path, "read", fs::read(path))
}

fn write(path: impl AsRef<Path>, bytes: impl AsRef<[u8]>) {
    let path = path.as_ref();
    at(path, "write", fs::write(path, bytes))
}

fn metadata(path: impl AsRef<Path>) -> fs::Metadata {
    let path = path.as_ref();
    at(path, "stat", fs::metadata(path))
}

fn sync_directory(path: &Path) {
    let file = at(path, "open directory for sync", File::open(path));
    at(path, "sync directory", file.sync_all());
}

fn restore(corpus: &Corpus, row: &Row, root: &Path, expected: Option<&Expected>) {
    for entry in &row.native_input {
        let mut name = entry.path.clone();
        let mut raw = entry.blob.as_ref().map(|key| blob(corpus, key));
        if let Some(expected) = expected {
            let old = format!("output/handoffs/{}.json", expected.old_id);
            if name == old {
                assert_eq!(entry.blob, row.archive);
                name = format!("output/handoffs/{}.json", expected.id);
                raw = Some(expected.bytes.clone());
            }
        }
        // create_dir_all("missing/.") does not materialize "missing": Rust's
        // normalized parent is already its existing parent. Keep the root slot
        // as the root itself, not a terminal-dot alias of a nonexistent root.
        let path = if name == "." {
            root.to_path_buf()
        } else {
            root.join(relative(&name))
        };
        match entry.kind.as_str() {
            "directory" => at(&path, "restore directory", fs::create_dir_all(&path)),
            "file" => write(&path, raw.unwrap()),
            "symlink" => at(
                &path,
                "restore symlink",
                symlink(entry.target.as_ref().unwrap(), &path),
            ),
            "fifo" => {
                let encoded = CString::new(path.as_os_str().as_bytes()).unwrap();
                if unsafe { libc::mkfifo(encoded.as_ptr(), entry.mode as libc::mode_t) } != 0 {
                    panic!(
                        "{}: restore FIFO {}: {}",
                        row.id,
                        path.display(),
                        io::Error::last_os_error()
                    );
                }
            }
            other => panic!("unsupported historical fixture entry {other}"),
        }
        if entry.kind != "symlink" {
            at(
                &path,
                "restore permissions",
                fs::set_permissions(&path, fs::Permissions::from_mode(entry.mode)),
            );
        }
    }
}

// Original snapshot includes file bytes, full mode, mtime and inode, and special
// inode/mode; directory mtimes are deliberately not normalized or compared.
#[derive(Debug, PartialEq)]
struct State {
    mode: u32,
    device: u64,
    inode: Option<u64>,
    mtime: Option<(i64, i64)>,
    data: Vec<u8>,
}

fn snapshot(root: &Path) -> BTreeMap<PathBuf, State> {
    fn visit(root: &Path, path: &Path, out: &mut BTreeMap<PathBuf, State>) {
        let m = at(path, "snapshot lstat", fs::symlink_metadata(path));
        let file = m.file_type();
        let data = if file.is_file() {
            read(path)
        } else if file.is_symlink() {
            at(path, "snapshot readlink", fs::read_link(path))
                .as_os_str()
                .as_bytes()
                .to_vec()
        } else {
            Vec::new()
        };
        out.insert(
            path.strip_prefix(root).unwrap().to_owned(),
            State {
                mode: m.mode(),
                device: m.dev(),
                inode: (!file.is_dir()).then_some(m.ino()),
                mtime: file.is_file().then_some((m.mtime(), m.mtime_nsec())),
                data,
            },
        );
        if file.is_dir() {
            for child in at(path, "snapshot readdir", fs::read_dir(path)) {
                visit(
                    root,
                    &at(path, "snapshot directory entry", child).path(),
                    out,
                );
            }
        }
    }
    let mut out = BTreeMap::new();
    visit(root, root, &mut out);
    out
}

fn unchanged(
    before: &BTreeMap<PathBuf, State>,
    after: &BTreeMap<PathBuf, State>,
    capture: bool,
    capacity: bool,
) {
    for (path, state) in before {
        assert_eq!(
            after.get(path),
            Some(state),
            "changed original input: {}",
            path.display()
        );
    }
    for path in after.keys().filter(|path| !before.contains_key(*path)) {
        assert!(
            (capture || capacity) && path == Path::new("state/.workspace.lock")
                || capture && path.starts_with("output/handoffs"),
            "unexpected effect: {}",
            path.display()
        );
    }
}

struct OwnedChild(Child);
impl Drop for OwnedChild {
    fn drop(&mut self) {
        if self.0.try_wait().ok().flatten().is_none() {
            unsafe {
                libc::kill(-(self.0.id() as i32), libc::SIGKILL);
            }
            self.0.kill().ok();
            self.0.wait().expect("reap collection CLI");
        }
    }
}

fn spawn_cli(binary: &Path, directory: &Path, args: &[&str]) -> OwnedChild {
    // Files avoid pipe backpressure; ownership/drop bounds even a FIFO regression.
    let out = directory.join("cli.stdout");
    let err = directory.join("cli.stderr");
    OwnedChild(
        Command::new(binary)
            .args(args)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("LANG", "C.UTF-8")
            .env("TMPDIR", directory)
            .env("COVEN_MULTIPLEXER", "")
            .current_dir(directory)
            .stdin(Stdio::null())
            .stdout(at(&out, "create CLI stdout", File::create(&out)))
            .stderr(at(&err, "create CLI stderr", File::create(&err)))
            .process_group(0)
            .spawn()
            .unwrap(),
    )
}

fn finish_cli(mut child: OwnedChild, directory: &Path) -> (i32, Vec<u8>, Vec<u8>) {
    let deadline = Instant::now() + Duration::from_secs(12);
    let status = loop {
        if let Some(status) = child.0.try_wait().unwrap() {
            break status;
        }
        assert!(Instant::now() < deadline, "collection CLI timeout");
        thread::sleep(Duration::from_millis(5));
    };
    (
        status.code().unwrap(),
        read(directory.join("cli.stdout")),
        read(directory.join("cli.stderr")),
    )
}

fn cli(binary: &Path, directory: &Path, args: &[&str]) -> (i32, Vec<u8>, Vec<u8>) {
    finish_cli(spawn_cli(binary, directory, args), directory)
}

fn collect_cli(
    binary: &Path,
    directory: &Path,
    root: &Path,
    source: &Path,
    row: &Row,
) -> (i32, Vec<u8>, Vec<u8>) {
    cli(
        binary,
        directory,
        &[
            "handoff",
            "collect",
            root.to_str().unwrap(),
            "--file",
            source.to_str().unwrap(),
            "--expect-sha256",
            &row.digest,
            "--expect-tasks-revision",
            &row.revision,
            "--json",
        ],
    )
}

fn check_streams(streams: &Streams) {
    assert_eq!(sha(streams.stdout.as_bytes()), streams.stdout_sha256);
    assert_eq!(sha(streams.stderr.as_bytes()), streams.stderr_sha256);
}

fn release() {
    let mut line = String::new();
    io::stdin().read_line(&mut line).unwrap();
    assert_eq!(line, "go\n");
}

pub fn probe(directory: &Path) {
    let independent = std::env::var("COVEN_INTEGRATION_TASKS_INDEPENDENT").unwrap() == "1";
    let root = directory.join("workspace");
    let request: Value = serde_json::from_slice(&read(directory.join("request.json"))).unwrap();
    announce("READY");
    release();
    let result = if independent {
        announce("ATTEMPT");
        let deadline = Instant::now() + Duration::from_secs(8);
        let _guard = loop {
            if let Some(file) = independent_lock(&root) {
                break file;
            }
            assert!(Instant::now() < deadline, "OS publisher lock timeout");
            thread::sleep(Duration::from_millis(2));
        };
        if request["barrier"] == true {
            announce("LOCKED");
            release();
        }
        let bytes = read(directory.join("expected.archive"));
        let target = root.join("output/handoffs").join(format!(
            "{}.json",
            request["collection_id"].as_str().unwrap()
        ));
        let publication = if target.exists() {
            assert_eq!(read(&target), bytes);
            "existing"
        } else {
            let folder = target.parent().unwrap();
            if !folder.exists() {
                at(
                    folder,
                    "create independent archive directory",
                    fs::create_dir(folder),
                );
                at(
                    folder,
                    "set independent archive directory mode",
                    fs::set_permissions(folder, fs::Permissions::from_mode(0o700)),
                );
            }
            let temp = folder.join(".handoff-independent.tmp");
            let mut file = at(
                &temp,
                "create independent publication temp",
                OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .mode(0o600)
                    .open(&temp),
            );
            at(
                &temp,
                "write independent publication temp",
                file.write_all(&bytes),
            );
            at(&temp, "sync independent publication temp", file.sync_all());
            at(
                &target,
                "hard-link independent publication",
                fs::hard_link(&temp, &target),
            );
            sync_directory(folder);
            at(
                &temp,
                "remove independent publication temp",
                fs::remove_file(&temp),
            );
            sync_directory(folder);
            sync_directory(folder.parent().unwrap());
            "created"
        };
        let mut result = request["report"].clone();
        result["publication"] = publication.into();
        result
    } else {
        announce("STARTED");
        serde_json::to_value(
            coven::collection::collect(
                &root,
                &directory.join("source.json"),
                request["digest"].as_str().unwrap(),
                request["revision"].as_str().unwrap(),
            )
            .unwrap(),
        )
        .unwrap()
    };
    write(
        directory.join(if independent {
            "independent.result"
        } else {
            "native.result"
        }),
        serde_json::to_vec(&result).unwrap(),
    );
    announce("DONE");
}

fn peer(directory: &Path, independent: bool) -> Probe {
    Probe::spawn(
        "native_collection_publication_probe",
        "COVEN_COLLECTION_PROBE",
        directory,
        independent,
    )
}

fn peer_result(directory: &Path, independent: bool) -> Value {
    serde_json::from_slice(&read(directory.join(if independent {
        "independent.result"
    } else {
        "native.result"
    })))
    .unwrap()
}

pub fn run(binary: &Path) {
    assert_eq!(sha(CORPUS), CORPUS_SHA);
    assert_eq!(sha(PROVENANCE), PROVENANCE_SHA);
    let provenance: Value = serde_json::from_slice(PROVENANCE).unwrap();
    assert_eq!(
        provenance["capture_tool_sha256"],
        "665925f69c540ff4af0071f9613788aabd7164ae709a40a38f7428ae0d69c374"
    );
    assert_eq!(
        provenance["source_sha256"]["tests/_collection_parity.py"],
        "937c3368853b5e3b28652c2d1117012ecf9e8c629690bfe176d4f01637b9c1e5"
    );
    assert_eq!(provenance["corpus_sha256"], CORPUS_SHA);
    assert_eq!(provenance["historical_commit"], PIN);
    assert_eq!(provenance["counted_cases"], 16);
    assert_eq!(provenance["ordered_ids"], serde_json::json!(IDS));
    assert_eq!(provenance["repeated_capture_identical"], true);
    assert_eq!(
        provenance["source_sha256"]
            .as_object()
            .unwrap()
            .keys()
            .filter(|key| key.starts_with("runner/"))
            .count(),
        25
    );
    let corpus: Corpus = serde_json::from_slice(CORPUS).unwrap();
    assert_eq!(corpus.schema_version, 1);
    assert_eq!(corpus.historical_commit, PIN);
    assert!(corpus.captured_root.starts_with('/'));
    assert_eq!(
        corpus.original_summary,
        serde_json::json!({"native_python_collection_cases":16,"native_task_or_runtime_mutations":false})
    );
    assert_eq!(
        corpus
            .cases
            .iter()
            .map(|row| row.id.as_str())
            .collect::<Vec<_>>(),
        IDS
    );
    for key in corpus.blobs.keys() {
        blob(&corpus, key);
    }
    let temporary = tempdir();
    let mut counts = BTreeMap::<&str, usize>::new();
    for row in &corpus.cases {
        check_streams(&row.reference);
        assert!(
            row.workspace
                .starts_with(&format!("{}/", corpus.captured_root))
        );
        assert!(!row.input.is_empty() && !row.output.is_empty());
        if row.id == "unsupported-native-context-profile" {
            assert_eq!(row.native_input, row.output);
            assert_eq!(row.reference.code, 0);
        } else {
            assert_eq!(row.native_input, row.input);
            assert_eq!(row.native_code, row.reference.code);
        }
        let directory = temporary.path().join(&row.id);
        at(
            &directory,
            "create case directory",
            fs::create_dir(&directory),
        );
        let root = directory.join("workspace");
        let source = directory.join("source.json");
        write(&source, blob(&corpus, &row.source));
        let expected = expected(&corpus, row, &root);
        restore(&corpus, row, &root, expected.as_ref());
        let before = snapshot(&root);
        if row.id == "prepared" {
            let guard = coven::storage::WorkspaceGuard::acquire(&root, Duration::ZERO).unwrap();
            assert_eq!(
                coven::execution::guard_task_mutation(&root, "task", &guard)
                    .unwrap_err()
                    .code(),
                "prepared_attempt_blocks_mutation"
            );
            drop(guard);
            assert_eq!(snapshot(&root), before);
        }
        if row.native_code != 0 {
            let (code, out, err) = collect_cli(binary, &directory, &root, &source, row);
            assert_eq!(code, 1, "{}: {}", row.id, String::from_utf8_lossy(&err));
            assert!(out.is_empty(), "{}: unexpected success stdout", row.id);
            if let Some(error) = &row.native_error {
                assert!(String::from_utf8_lossy(&err).contains(error));
            }
            let failure = coven::collection::collect(&root, &source, &row.digest, &row.revision)
                .err()
                .expect("SDK must refuse");
            if let Some(error) = &row.native_error {
                assert_eq!(failure.code(), error);
            }
            let after = snapshot(&root);
            unchanged(&before, &after, false, row.id == "reject-capacity");
            if row.id != "reject-capacity" {
                assert_eq!(before, after);
            }
            *counts
                .entry(if row.native_error.is_some() {
                    "native-profile"
                } else {
                    "rejection"
                })
                .or_default() += 1;
            continue;
        }
        let expected = expected.unwrap();
        let captured: Value = serde_json::from_str(&row.reference.stdout).unwrap();
        let mut created = bind_report(captured, row, &root, &expected);
        created["publication"] = "created".into();
        let mut existing = created.clone();
        existing["publication"] = "existing".into();
        assert_eq!(
            bind_report(row.replay.clone().unwrap(), row, &root, &expected),
            existing
        );
        write(directory.join("expected.archive"), &expected.bytes);
        write(directory.join("request.json"), serde_json::to_vec(&serde_json::json!({
            "collection_id":expected.id,"digest":row.digest,"revision":row.revision,"report":created
        })).unwrap());
        let result = match row.id.as_str() {
            "python-first" => {
                let mut other = peer(&directory, true);
                other.ready("READY");
                other.send("go");
                other.ready("DONE");
                other.finish();
                assert_eq!(peer_result(&directory, true), created);
                let artifact = root.join(format!("output/handoffs/{}.json", expected.id));
                let before_replay = metadata(&artifact);
                let lock_before = metadata(root.join("state/.workspace.lock"));
                let (code, out, err) = collect_cli(binary, &directory, &root, &source, row);
                assert_eq!(code, 0, "{}", String::from_utf8_lossy(&err));
                let after_replay = metadata(&artifact);
                let lock_after = metadata(root.join("state/.workspace.lock"));
                assert_eq!(
                    (lock_before.dev(), lock_before.ino()),
                    (lock_after.dev(), lock_after.ino())
                );
                assert_eq!(
                    (
                        before_replay.ino(),
                        before_replay.mtime(),
                        before_replay.mtime_nsec()
                    ),
                    (
                        after_replay.ino(),
                        after_replay.mtime(),
                        after_replay.mtime_nsec()
                    )
                );
                let result: Value = serde_json::from_slice(&out).unwrap();
                assert_eq!(result, existing);
                result
            }
            "competing" => {
                let mut other = peer(&directory, true);
                other.ready("READY");
                let native = spawn_cli(
                    binary,
                    &directory,
                    &[
                        "handoff",
                        "collect",
                        root.to_str().unwrap(),
                        "--file",
                        source.to_str().unwrap(),
                        "--expect-sha256",
                        &row.digest,
                        "--expect-tasks-revision",
                        &row.revision,
                        "--json",
                    ],
                );
                other.send("go");
                let (code, out, err) = finish_cli(native, &directory);
                assert_eq!(code, 0, "{}", String::from_utf8_lossy(&err));
                other.ready("DONE");
                other.finish();
                let native: Value = serde_json::from_slice(&out).unwrap();
                let other = peer_result(&directory, true);
                assert_eq!(
                    [
                        native["publication"].as_str().unwrap(),
                        other["publication"].as_str().unwrap()
                    ]
                    .into_iter()
                    .collect::<BTreeSet<_>>(),
                    BTreeSet::from(["created", "existing"])
                );
                assert_eq!(
                    native,
                    if native["publication"] == "created" {
                        created.clone()
                    } else {
                        existing.clone()
                    }
                );
                assert_eq!(
                    other,
                    if other["publication"] == "created" {
                        created.clone()
                    } else {
                        existing.clone()
                    }
                );
                assert_eq!(
                    at(
                        &root.join("output/handoffs"),
                        "count concurrent archives",
                        fs::read_dir(root.join("output/handoffs"))
                    )
                    .count(),
                    1
                );
                native
            }
            _ => {
                let (code, out, err) = collect_cli(binary, &directory, &root, &source, row);
                assert_eq!(code, 0, "{}: {}", row.id, String::from_utf8_lossy(&err));
                let result: Value = serde_json::from_slice(&out).unwrap();
                assert_eq!(
                    result,
                    if row.id == "fifo-controls" {
                        existing.clone()
                    } else {
                        created.clone()
                    }
                );
                result
            }
        };
        assert_eq!(result["collection_id"], expected.id);
        let artifact = root.join(format!("output/handoffs/{}.json", expected.id));
        assert_eq!(read(&artifact), expected.bytes);
        assert_eq!(metadata(&artifact).mode() & 0o777, 0o600);
        let published = snapshot(&root);
        unchanged(&before, &published, true, false);
        if row.id == "fifo-controls" {
            assert_eq!(before, published);
        }
        let identity = metadata(root.join("state/.workspace.lock"));
        if row.id == "native-first" {
            let mut other = peer(&directory, true);
            other.ready("READY");
            other.send("go");
            other.ready("DONE");
            other.finish();
            assert_eq!(peer_result(&directory, true), existing);
            assert_eq!(snapshot(&root), published);
        }
        if row.id == "competing" {
            // Additional uncounted, correlated lock windows. The free race above
            // retains its real winner; these prove neither writer bypasses the
            // other owner's flock, and that replays never replace the artifact.
            assert!(!directory.join("native.result").exists());
            let request_path = directory.join("request.json");
            let mut request: Value = serde_json::from_slice(&read(&request_path)).unwrap();
            request["barrier"] = true.into();
            write(&request_path, serde_json::to_vec(&request).unwrap());
            let mut other = peer(&directory, true);
            other.ready("READY");
            other.send("go");
            other.ready("LOCKED");
            let mut native = peer(&directory, false);
            native.ready("READY");
            native.send("go");
            native.ready("STARTED");
            thread::sleep(Duration::from_millis(100));
            assert!(!directory.join("native.result").exists());
            assert_eq!(snapshot(&root), published);
            other.send("go");
            other.ready("DONE");
            native.ready("DONE");
            other.finish();
            native.finish();
            assert_eq!(peer_result(&directory, true), existing);
            assert_eq!(peer_result(&directory, false), existing);

            request["barrier"] = false.into();
            write(&request_path, serde_json::to_vec(&request).unwrap());
            let result_path = directory.join("independent.result");
            at(
                &result_path,
                "remove previous independent result",
                fs::remove_file(&result_path),
            );
            let guard = coven::storage::WorkspaceGuard::acquire(&root, Duration::ZERO).unwrap();
            let mut other = peer(&directory, true);
            other.ready("READY");
            other.send("go");
            other.ready("ATTEMPT");
            thread::sleep(Duration::from_millis(100));
            assert!(!directory.join("independent.result").exists());
            assert_eq!(snapshot(&root), published);
            drop(guard);
            other.ready("DONE");
            other.finish();
            assert_eq!(peer_result(&directory, true), existing);
            assert_eq!(snapshot(&root), published);
        }
        let replay = serde_json::to_value(
            coven::collection::collect(&root, &source, &row.digest, &row.revision).unwrap(),
        )
        .unwrap();
        assert_eq!(replay, existing);
        assert_eq!(
            snapshot(&root),
            published,
            "idempotence includes same file inode/mtime"
        );
        let lock = metadata(root.join("state/.workspace.lock"));
        assert_eq!((identity.dev(), identity.ino()), (lock.dev(), lock.ino()));
        if let Some(inspect) = &row.inspect {
            let report =
                serde_json::to_value(coven::archive::inspect(&root, &expected.id).unwrap())
                    .unwrap();
            assert_eq!(report, bind_report(inspect.clone(), row, &root, &expected));
            let validation =
                serde_json::to_value(coven::archive::validate_file(&source).unwrap()).unwrap();
            assert_eq!(validation, *row.validation.as_ref().unwrap());
            assert_eq!(report["handoff"], validation["handoff"]);
            assert_eq!(snapshot(&root), published);
        }
        if row.id == "prepared" {
            let refusal = row.assignment_refusal.as_ref().unwrap();
            check_streams(refusal);
            assert_eq!(refusal.code, 1);
            let before = snapshot(&root);
            let guard = coven::storage::WorkspaceGuard::acquire(&root, Duration::ZERO).unwrap();
            assert_eq!(
                coven::execution::guard_task_mutation(&root, "task", &guard)
                    .unwrap_err()
                    .code(),
                "prepared_attempt_blocks_mutation"
            );
            drop(guard);
            let (code, _, _) = cli(
                binary,
                &directory,
                &["task", "assign", root.to_str().unwrap(), "task", "operator"],
            );
            assert_eq!(
                code, 1,
                "collected completed claim must not release prepared reservation"
            );
            assert_eq!(snapshot(&root), before);
        }
        *counts
            .entry(match row.id.as_str() {
                "native-first" | "python-first" => "writer-order",
                "competing" => "publication-CAS",
                "active-ledger" => "active-authority",
                "fifo-controls" => "FIFO",
                "prepared" => "prepared-reservation",
                _ => unreachable!(),
            })
            .or_default() += 1;
    }
    assert_eq!(
        counts,
        BTreeMap::from([
            ("writer-order", 2),
            ("publication-CAS", 1),
            ("active-authority", 1),
            ("FIFO", 1),
            ("prepared-reservation", 1),
            ("rejection", 9),
            ("native-profile", 1)
        ])
    );
    println!(
        "{{\"native_python_collection_cases\": 16, \"native_task_or_runtime_mutations\": false}}"
    );
}
