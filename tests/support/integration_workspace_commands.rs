//! Complete historical workspace requests plus live native I/O and OS contenders.
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::Deserialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::CString,
    fs::{self, File, OpenOptions},
    io::{Read, Seek, SeekFrom},
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::{
            ffi::OsStrExt,
            fs::{MetadataExt, PermissionsExt, symlink},
            process::CommandExt,
        },
    },
    path::{Component, Path, PathBuf},
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

const TOKEN: &str = "__INTEGRATION_WORKSPACE_RUN__";
const PIN: &str = "a6ab8bfa27a069e21bb6126c1a40f453b5dae252";
const CORPUS: &[u8] = include_bytes!("../retirement/fixtures/integration_workspace_commands.json");
const PROVENANCE: &[u8] =
    include_bytes!("../retirement/fixtures/integration_workspace_commands_provenance.json");
const PROVENANCE_SHA: &str = "6572ed5264ae2ebce7f631690788691ffb50cf62f28a750f858652119a16991d";

pub fn sha(raw: &[u8]) -> String {
    format!("{:x}", Sha256::digest(raw))
}

pub fn assert_fixture_bytes(label: &str, actual: &[u8], expected: &[u8]) {
    if actual == expected {
        return;
    }
    let offset = actual
        .iter()
        .zip(expected)
        .position(|(a, b)| a != b)
        .unwrap_or(actual.len().min(expected.len()));
    // Callers supply only owned fixture files or their CLI output.
    let context = |raw: &[u8]| {
        let start = offset.saturating_sub(32).min(raw.len());
        let end = offset.saturating_add(64).min(raw.len());
        let escaped: String = raw[start..end]
            .iter()
            .flat_map(|byte| std::ascii::escape_default(*byte))
            .map(char::from)
            .collect();
        format!("bytes[{start}..{end}]={escaped:?}")
    };
    panic!(
        "{label}: first difference at byte {offset}; actual length={} sha256={} {}; expected length={} sha256={} {}",
        actual.len(),
        sha(actual),
        context(actual),
        expected.len(),
        sha(expected),
        context(expected)
    );
}

pub fn tempdir(prefix: &str) -> tempfile::TempDir {
    let cache = std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").unwrap()).join(".cache"))
        .join("agent-test-runs")
        .canonicalize()
        .expect("pre-existing disk-backed cache");
    assert!(!cache.starts_with("/tmp") && !cache.starts_with("/dev/shm"));
    #[cfg(target_os = "linux")]
    {
        let path = CString::new(cache.as_os_str().as_bytes()).unwrap();
        let mut info = std::mem::MaybeUninit::<libc::statfs>::uninit();
        assert_eq!(unsafe { libc::statfs(path.as_ptr(), info.as_mut_ptr()) }, 0);
        let info = unsafe { info.assume_init() };
        assert_ne!(info.f_type, libc::TMPFS_MAGIC);
        assert!(info.f_bavail as u128 * info.f_bsize as u128 > 1024 * 1024 * 1024);
    }
    tempfile::Builder::new()
        .prefix(prefix)
        .tempdir_in(cache)
        .unwrap()
}

#[derive(Debug, PartialEq, Eq)]
pub struct Streams {
    pub code: i32,
    pub out: Vec<u8>,
    pub err: Vec<u8>,
}

pub struct Process {
    child: Child,
    out: tempfile::NamedTempFile,
    err: tempfile::NamedTempFile,
    done: bool,
}
impl Process {
    pub fn id(&self) -> u32 {
        self.child.id()
    }
    pub fn spawn(command: &mut Command, run: &Path) -> Self {
        let out = tempfile::NamedTempFile::new_in(run).unwrap();
        let err = tempfile::NamedTempFile::new_in(run).unwrap();
        let child = command
            .stdin(Stdio::null())
            .stdout(out.reopen().unwrap())
            .stderr(err.reopen().unwrap())
            .process_group(0)
            .spawn()
            .unwrap();
        Self {
            child,
            out,
            err,
            done: false,
        }
    }
    pub fn pending(&mut self) -> bool {
        self.child.try_wait().unwrap().is_none()
    }
    pub fn kill(&mut self) {
        unsafe {
            libc::kill(-(self.child.id() as i32), libc::SIGKILL);
        }
        self.child.wait().unwrap();
        self.done = true;
    }
    pub fn finish(mut self) -> Streams {
        let deadline = Instant::now() + Duration::from_secs(20);
        let status = loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                break status;
            }
            assert!(Instant::now() < deadline, "CLI deadline exceeded");
            std::thread::sleep(Duration::from_millis(5));
        };
        self.done = true;
        let mut out = Vec::new();
        let mut err = Vec::new();
        self.out.as_file_mut().seek(SeekFrom::Start(0)).unwrap();
        self.err.as_file_mut().seek(SeekFrom::Start(0)).unwrap();
        self.out.as_file_mut().read_to_end(&mut out).unwrap();
        self.err.as_file_mut().read_to_end(&mut err).unwrap();
        std::str::from_utf8(&out).unwrap();
        std::str::from_utf8(&err).unwrap();
        Streams {
            code: status.code().expect("CLI must not die from a signal"),
            out,
            err,
        }
    }
}
impl Drop for Process {
    fn drop(&mut self) {
        // Also stop any descendants before run-directory teardown.
        unsafe {
            libc::kill(-(self.child.id() as i32), libc::SIGKILL);
        }
        if !self.done {
            let _ = self.child.wait();
        }
    }
}

pub fn command(binary: &Path, run: &Path, cwd: &Path) -> Command {
    let mut command = Command::new(binary);
    unsafe {
        command.pre_exec(|| {
            libc::umask(0o022);
            Ok(())
        });
    }
    command
        .current_dir(cwd)
        .env_clear()
        .env("HOME", run.join("home"))
        .env("PATH", "")
        .env("COVEN_COMMAND", "coven")
        .env("COVEN_MULTIPLEXER", "")
        .env("TMPDIR", run)
        .env("LANG", "C.UTF-8")
        .env("LC_ALL", "C.UTF-8");
    for key in ["CONFIG", "DATA", "CACHE", "STATE", "RUNTIME"] {
        command.env(
            format!(
                "XDG_{key}_{}",
                if key == "RUNTIME" { "DIR" } else { "HOME" }
            ),
            run.join("home").join(key.to_lowercase()),
        );
    }
    command
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    path: String,
    mode: u32,
    links: u64,
    kind: String,
    blob: Option<String>,
    target: Option<String>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Blob {
    length: usize,
    chunks: Vec<(String, usize)>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Envelope {
    id: String,
    json: String,
    sha256: String,
}
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct Transition {
    inode_same: bool,
    mtime_same: bool,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Row {
    id: String,
    scenario: String,
    argv: Vec<String>,
    cwd: String,
    input: String,
    output: String,
    code: i32,
    stdout: String,
    stderr: String,
    transition: BTreeMap<String, Transition>,
    profile: Option<String>,
    location: Value,
    allowed: Option<Vec<String>>,
    warning: Option<bool>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Source {
    schema: u32,
    pin: String,
    kind: String,
    rows: Vec<Envelope>,
    scenarios: Vec<Value>,
    counts: BTreeMap<String, usize>,
    blobs: BTreeMap<String, Blob>,
    trees: BTreeMap<String, String>,
    auxiliary: Value,
    literal: String,
    source_sha256: BTreeMap<String, String>,
}
struct Corpus {
    rows: Vec<Row>,
    scenarios: Vec<Value>,
    counts: BTreeMap<String, usize>,
    blobs: BTreeMap<String, Vec<u8>>,
    trees: BTreeMap<String, Vec<Entry>>,
    auxiliary: Value,
    literal: String,
}
impl Corpus {
    fn load() -> Self {
        assert_eq!(sha(PROVENANCE), PROVENANCE_SHA, "provenance pin");
        let proof: Value = serde_json::from_slice(PROVENANCE).unwrap();
        assert_eq!(proof["pin"], PIN);
        assert_eq!(proof["corpus_sha256"].as_str().unwrap(), sha(CORPUS));
        let source: Source = serde_json::from_slice(CORPUS).unwrap();
        assert_eq!(
            (source.schema, source.pin.as_str(), source.kind.as_str()),
            (1, PIN, "commands")
        );
        assert_eq!(
            source.scenarios,
            proof["scenario_manifest"].as_array().unwrap().clone()
        );
        assert_eq!(
            serde_json::to_value(&source.source_sha256).unwrap(),
            proof["source_sha256"]
        );
        assert_eq!(
            source
                .source_sha256
                .keys()
                .filter(|p| p.starts_with("runner/") && p.ends_with(".py"))
                .count(),
            25
        );
        assert_eq!(source.scenarios.len(), 348);
        assert_eq!(source.rows.len(), 373);
        let mut ids = BTreeSet::new();
        let mut counts = BTreeMap::new();
        let mut ordered_operations = Vec::new();
        for scenario in &source.scenarios {
            assert!(ids.insert(scenario["id"].as_str().unwrap()));
            *counts
                .entry(scenario["category"].as_str().unwrap().to_owned())
                .or_insert(0usize) += 1;
            for operation in scenario["operations"].as_array().unwrap() {
                ordered_operations.push(operation.as_str().unwrap().to_owned());
            }
        }
        assert_eq!(counts, source.counts);
        let original_counts: BTreeMap<String, usize> = serde_json::from_str(r#"{"active-projection":5,"command-matrix":30,"corrupt-log-effects":9,"full-preflight":30,"goal-read-not-clear":14,"history-bytes":48,"legacy-values":36,"managed-paths":10,"missing-logs-parent":5,"mixed-flock-writers":4,"mode-time-inode":3,"native-profiles":21,"native-stdout-io":2,"offline-command-loop":1,"parser":47,"preflight-order":20,"reads-no-lock-no-writes":3,"runtime-controls":15,"semantic-before-load":2,"strict-history":10,"workspace-marker":8,"workspace-selection":25}"#).unwrap();
        assert_eq!(counts, original_counts);
        let mut rows = Vec::new();
        for (envelope, id) in source.rows.into_iter().zip(ordered_operations.iter()) {
            assert_eq!(&envelope.id, id);
            assert_eq!(sha(envelope.json.as_bytes()), envelope.sha256);
            let row: Row = serde_json::from_str(&envelope.json).unwrap();
            assert_eq!(row.id, envelope.id);
            assert!(ids.contains(row.scenario.as_str()));
            rows.push(row);
        }
        assert_eq!(rows.len(), ordered_operations.len());
        let blobs: BTreeMap<_, _> = source
            .blobs
            .into_iter()
            .map(|(key, blob)| {
                assert!(blob.length <= 40 * 1024 * 1024);
                let mut raw = Vec::with_capacity(blob.length);
                for (part, count) in blob.chunks {
                    let part = STANDARD.decode(part).unwrap();
                    assert!(!part.is_empty() && part.len() <= 4096 && count > 0);
                    assert!(raw.len() + part.len() * count <= blob.length);
                    for _ in 0..count {
                        raw.extend_from_slice(&part);
                    }
                }
                assert_eq!(raw.len(), blob.length);
                assert_eq!(sha(&raw), key);
                (key, raw)
            })
            .collect();
        let trees = source
            .trees
            .into_iter()
            .map(|(key, raw)| {
                assert_eq!(sha(raw.as_bytes()), key);
                let entries: Vec<Entry> = serde_json::from_str(&raw).unwrap();
                let mut names = BTreeSet::new();
                for entry in &entries {
                    assert!(
                        Path::new(&entry.path)
                            .components()
                            .all(|c| matches!(c, Component::Normal(_)))
                    );
                    assert!(names.insert(entry.path.clone()));
                    if let Some(blob) = &entry.blob {
                        assert!(blobs.contains_key(blob));
                    }
                }
                (key, entries)
            })
            .collect();
        Self {
            rows,
            scenarios: source.scenarios,
            counts: source.counts,
            blobs,
            trees,
            auxiliary: source.auxiliary,
            literal: source.literal,
        }
    }
    fn bind(&self, text: &str, run: &Path) -> String {
        text.replace(TOKEN, run.to_str().unwrap())
    }
    fn bytes(&self, key: &str, run: &Path) -> Vec<u8> {
        replace(
            &self.blobs[key],
            TOKEN.as_bytes(),
            run.as_os_str().as_bytes(),
        )
    }
    fn install(&self, tree: &str, cwd: &Path, run: &Path, location: Option<&Value>) {
        if cwd.exists() {
            fs::remove_dir_all(cwd).unwrap();
        }
        fs::create_dir_all(cwd).unwrap();
        for entry in &self.trees[tree] {
            let path = cwd.join(&entry.path);
            match entry.kind.as_str() {
                "dir" => fs::create_dir_all(&path).unwrap(),
                "link" => symlink(self.bind(entry.target.as_ref().unwrap(), run), &path).unwrap(),
                "file" => {
                    let mut raw = self.bytes(entry.blob.as_ref().unwrap(), run);
                    if entry.path == "state/runtime-launch-control.json" {
                        if let (Some(old), Ok(control)) =
                            (location, serde_json::from_slice::<Value>(&raw))
                        {
                            if control.get("location").is_some() {
                                let metadata = fs::metadata(cwd).unwrap();
                                for (key, number) in
                                    [("device", metadata.dev()), ("inode", metadata.ino())]
                                {
                                    assert_eq!(control["location"][key], old[key]);
                                    raw = replace_once(
                                        &raw,
                                        format!("\"{key}\":{}", old[key]).as_bytes(),
                                        format!("\"{key}\":{number}").as_bytes(),
                                    );
                                }
                            }
                        }
                    }
                    fs::write(path, raw).unwrap();
                }
                _ => panic!("invalid fixture entry"),
            }
        }
        for entry in self.trees[tree].iter().rev() {
            let path = cwd.join(&entry.path);
            if entry.kind != "link" {
                fs::set_permissions(&path, fs::Permissions::from_mode(entry.mode)).unwrap();
            }
            let path = CString::new(path.as_os_str().as_bytes()).unwrap();
            let times = [libc::timespec {
                tv_sec: 1,
                tv_nsec: 0,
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
}

pub fn replace(raw: &[u8], old: &[u8], new: &[u8]) -> Vec<u8> {
    assert!(!old.is_empty());
    let mut result = Vec::new();
    let mut start = 0;
    while let Some(offset) = raw[start..].windows(old.len()).position(|s| s == old) {
        let offset = start + offset;
        result.extend_from_slice(&raw[start..offset]);
        result.extend_from_slice(new);
        start = offset + old.len();
    }
    result.extend_from_slice(&raw[start..]);
    result
}
pub fn replace_once(raw: &[u8], old: &[u8], new: &[u8]) -> Vec<u8> {
    assert_eq!(
        raw.windows(old.len()).filter(|s| *s == old).count(),
        1,
        "specific expected metadata slot"
    );
    replace(raw, old, new)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Fact {
    pub kind: String,
    pub mode: u32,
    pub data: Vec<u8>,
    pub inode: u64,
    pub mtime: (i64, i64),
    pub links: u64,
}
pub fn files(root: &Path) -> BTreeMap<String, Fact> {
    fn visit(root: &Path, path: &Path, result: &mut BTreeMap<String, Fact>) {
        let mut children: Vec<_> = fs::read_dir(path)
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect();
        children.sort();
        for path in children {
            let metadata = fs::symlink_metadata(&path).unwrap();
            let kind = if metadata.is_symlink() {
                "link"
            } else if metadata.is_dir() {
                "dir"
            } else {
                assert!(metadata.is_file());
                "file"
            };
            let data = match kind {
                "link" => fs::read_link(&path)
                    .unwrap()
                    .as_os_str()
                    .as_bytes()
                    .to_vec(),
                "file" => fs::read(&path).unwrap(),
                _ => Vec::new(),
            };
            result.insert(
                path.strip_prefix(root).unwrap().to_str().unwrap().into(),
                Fact {
                    kind: kind.into(),
                    mode: metadata.mode() & 0o7777,
                    data,
                    inode: metadata.ino(),
                    mtime: (metadata.mtime(), metadata.mtime_nsec()),
                    links: metadata.nlink(),
                },
            );
            if kind == "dir" {
                visit(root, &path, result);
            }
        }
    }
    let mut result = BTreeMap::new();
    visit(root, root, &mut result);
    result
}

pub fn metadata(actual: &Value, field: &str) -> String {
    let text = actual[field].as_str().expect("metadata string");
    if field == "event_id" {
        assert_eq!(text.len(), 36);
        assert_eq!(&text[14..15], "4");
        assert!(matches!(&text[19..20], "8" | "9" | "a" | "b"));
        for (i, byte) in text.bytes().enumerate() {
            assert!(if [8, 13, 18, 23].contains(&i) {
                byte == b'-'
            } else {
                byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)
            });
        }
    } else {
        assert!(text.ends_with("+00:00") && (25..=32).contains(&text.len()));
        assert_eq!(&text[4..5], "-");
        assert_eq!(&text[7..8], "-");
        assert_eq!(&text[10..11], "T");
        assert_eq!(&text[13..14], ":");
        assert_eq!(&text[16..17], ":");
        if text.len() > 25 {
            assert_eq!(&text[19..20], ".");
        }
        for (i, byte) in text.bytes().enumerate().take(text.len() - 6) {
            assert!([4, 7, 10, 13, 16, 19].contains(&i) || byte.is_ascii_digit());
        }
        assert!((1..=12).contains(&text[5..7].parse::<u32>().unwrap()));
        assert!((1..=31).contains(&text[8..10].parse::<u32>().unwrap()));
        assert!(text[11..13].parse::<u32>().unwrap() < 24);
        assert!(
            text[14..16].parse::<u32>().unwrap() < 60 && text[17..19].parse::<u32>().unwrap() < 60
        );
    }
    text.to_owned()
}

pub fn log_bindings(
    expected: &[u8],
    actual: &[u8],
    prior: usize,
    bindings: &mut BTreeMap<String, String>,
) -> Vec<u8> {
    assert!(expected.len() >= prior && actual.len() >= prior);
    let expected_lines: Vec<_> = expected[prior..]
        .split(|b| *b == b'\n')
        .filter(|v| !v.is_empty())
        .collect();
    let actual_lines: Vec<_> = actual[prior..]
        .split(|b| *b == b'\n')
        .filter(|v| !v.is_empty())
        .collect();
    assert_eq!(expected_lines.len(), actual_lines.len());
    let mut result = expected[..prior].to_vec();
    for (old, new) in expected_lines.into_iter().zip(actual_lines) {
        let expected_value: Value = serde_json::from_slice(old).unwrap();
        let actual_value: Value = serde_json::from_slice(new).unwrap();
        let mut bound = old.to_vec();
        for field in ["ts", "event_id"] {
            if let Some(value) = expected_value.get(field) {
                let old = value.as_str().unwrap();
                let new = metadata(&actual_value, field);
                bound = replace_once(
                    &bound,
                    format!("\"{field}\":\"{old}\"").as_bytes(),
                    format!("\"{field}\":\"{new}\"").as_bytes(),
                );
                if let Some(previous) = bindings.insert(old.into(), new.clone()) {
                    assert_eq!(previous, new);
                }
            }
        }
        result.extend_from_slice(&bound);
        result.push(b'\n');
    }
    result
}

pub fn apply_bindings(mut raw: Vec<u8>, bindings: &BTreeMap<String, String>) -> Vec<u8> {
    for (old, new) in bindings {
        raw = replace(&raw, old.as_bytes(), new.as_bytes());
    }
    raw
}

fn check_row(
    corpus: &Corpus,
    row: &Row,
    binary: &Path,
    run: &Path,
    live: bool,
    bindings: &mut BTreeMap<String, String>,
) -> Streams {
    let cwd = PathBuf::from(corpus.bind(&row.cwd, run));
    let before = files(&cwd);
    // Hold replacement targets open so allocator inode reuse cannot mask a rewrite.
    let _held: Vec<_> = ["goal.md", "dashboard.md"]
        .into_iter()
        .filter_map(|p| File::open(cwd.join(p)).ok())
        .collect();
    let args: Vec<_> = row.argv.iter().map(|s| corpus.bind(s, run)).collect();
    let result = Process::spawn(command(binary, run, &cwd).args(&args), run).finish();
    let after = files(&cwd);
    assert!(
        before.keys().all(|path| after.contains_key(path)),
        "{} deleted an existing path",
        row.id
    );
    let profile_failure = row.profile.as_deref().filter(|s| *s != "accept");
    if let Some(error) = profile_failure {
        assert_eq!(row.code, 0, "historical unbounded admission");
        assert_eq!(result.code, 1, "{}", row.id);
        assert!(result.out.is_empty());
        let err = std::str::from_utf8(&result.err).unwrap();
        assert!(
            err.split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
                .any(|s| s == error),
            "{}: {err}",
            row.id
        );
        assert_eq!(before, after, "{} profile refusal effects", row.id);
        return result;
    }
    assert_eq!(result.code, row.code, "{}: {:?}", row.id, result.err);
    let expected_entries: BTreeMap<_, _> = corpus.trees[&row.output]
        .iter()
        .map(|e| (e.path.as_str(), e))
        .collect();
    let input_entries: BTreeMap<_, _> = corpus.trees[&row.input]
        .iter()
        .map(|e| (e.path.as_str(), e))
        .collect();
    if !live {
        assert_eq!(
            after.keys().map(String::as_str).collect::<Vec<_>>(),
            expected_entries.keys().copied().collect::<Vec<_>>(),
            "{} namespace",
            row.id
        );
    }
    for (path, actual) in &after {
        let old = before.get(path);
        let unchanged = if live {
            input_entries
                .get(path.as_str())
                .zip(expected_entries.get(path.as_str()))
                .is_some_and(|(a, b)| {
                    a.blob == b.blob
                        && a.kind == b.kind
                        && a.mode == b.mode
                        && row.transition[path].inode_same
                        && row.transition[path].mtime_same
                })
        } else {
            false
        };
        if live && (unchanged || !expected_entries.contains_key(path.as_str())) {
            assert_eq!(old, Some(actual), "{} unexpected effect {path}", row.id);
            continue;
        }
        let entry = expected_entries[path.as_str()];
        assert_eq!(actual.kind, entry.kind, "{} kind {path}", row.id);
        assert_eq!(actual.mode, entry.mode, "{} mode {path}", row.id);
        assert_eq!(actual.links, entry.links, "{} links {path}", row.id);
        let mut expected = if entry.kind == "file" {
            corpus.bytes(entry.blob.as_ref().unwrap(), run)
        } else if entry.kind == "link" {
            corpus
                .bind(entry.target.as_ref().unwrap(), run)
                .into_bytes()
        } else {
            Vec::new()
        };
        if path == "state/runtime-launch-control.json" {
            // This file is input authority, not produced by workspace commands.
            assert_eq!(old, Some(actual));
            continue;
        }
        if matches!(path.as_str(), "logs/events.jsonl" | "logs/messages.jsonl") {
            if old.map(|o| &o.data) != Some(&actual.data) {
                let old_data = old.map(|o| o.data.as_slice()).unwrap_or_default();
                if let Some(old) = old {
                    assert_eq!(old.inode, actual.inode, "append inode");
                }
                assert!(actual.data.starts_with(old_data), "append prefix");
                let prior_expected = input_entries
                    .get(path.as_str())
                    .and_then(|e| e.blob.as_ref())
                    .map(|key| corpus.bytes(key, run))
                    .unwrap_or_default();
                let prior = prior_expected.len();
                let prefix = apply_bindings(prior_expected, bindings);
                assert_fixture_bytes(
                    &format!("{} full history input guard {path}", row.id),
                    old_data,
                    &prefix,
                );
                let suffix = log_bindings(
                    &expected[prior..],
                    &actual.data[old_data.len()..],
                    0,
                    bindings,
                );
                expected = prefix;
                expected.extend_from_slice(&suffix);
            } else {
                expected = apply_bindings(expected, bindings);
            }
        } else {
            expected = apply_bindings(expected, bindings);
        }
        assert_fixture_bytes(
            &format!("{} complete bytes {path}", row.id),
            &actual.data,
            &expected,
        );
        if let Some(allowed) = &row.allowed {
            if !allowed.contains(path) {
                assert_eq!(old, Some(actual), "{} disallowed effect {path}", row.id);
            }
        }
        let transition = &row.transition[path];
        assert_eq!(
            old.is_some_and(|o| o.inode == actual.inode),
            transition.inode_same,
            "{} inode {path}",
            row.id
        );
        assert_eq!(
            old.is_some_and(|o| o.mtime == actual.mtime),
            transition.mtime_same,
            "{} mtime {path}",
            row.id
        );
    }
    let expected_out = apply_bindings(corpus.bytes(&row.stdout, run), bindings);
    assert_fixture_bytes(
        &format!("{} complete stdout", row.id),
        &result.out,
        &expected_out,
    );
    if row.warning.unwrap_or(false) {
        let prefix = "[WARN] Goal committed; secondary update failed:";
        let count = std::str::from_utf8(&corpus.blobs[&row.stderr])
            .unwrap()
            .matches(prefix)
            .count();
        assert!(count > 0);
        assert_eq!(
            std::str::from_utf8(&result.err)
                .unwrap()
                .matches(prefix)
                .count(),
            count
        );
    } else if row.code == 0 {
        assert!(result.err.is_empty());
        assert!(corpus.blobs[&row.stderr].is_empty());
    } else {
        assert!(!result.err.is_empty() && !corpus.blobs[&row.stderr].is_empty());
    }
    result
}

fn loop_init_bindings(
    corpus: &Corpus,
    row: &Row,
    cwd: &Path,
    run: &Path,
) -> BTreeMap<String, String> {
    let input = &corpus.trees[&row.input];
    let actual = files(cwd);
    let expected_entries: BTreeMap<_, _> = input.iter().map(|e| (e.path.as_str(), e)).collect();
    assert_eq!(
        actual.keys().map(String::as_str).collect::<Vec<_>>(),
        expected_entries.keys().copied().collect::<Vec<_>>(),
        "complete native init input namespace"
    );
    let config = corpus.bytes(expected_entries["coven.json"].blob.as_ref().unwrap(), run);
    let reference: Value = serde_json::from_slice(&config).unwrap();
    let generated: Value = serde_json::from_slice(&actual["coven.json"].data).unwrap();
    assert_eq!(reference["version"], 1);
    assert_eq!(
        reference["name"].as_str().unwrap(),
        cwd.file_name().unwrap().to_str().unwrap()
    );
    assert_eq!(
        reference.as_object().unwrap().len(),
        generated.as_object().unwrap().len()
    );
    for (key, value) in reference.as_object().unwrap() {
        if key != "created_at" {
            assert_eq!(
                generated.get(key),
                Some(value),
                "init configuration input field {key}"
            );
        }
    }
    let old_created = reference["created_at"].as_str().unwrap();
    metadata(&serde_json::json!({"ts": old_created}), "ts");
    let created = metadata(&serde_json::json!({"ts": generated["created_at"]}), "ts");

    let events = corpus.bytes(
        expected_entries["logs/events.jsonl"].blob.as_ref().unwrap(),
        run,
    );
    let observed_events = &actual["logs/events.jsonl"].data;
    let event: Value = serde_json::from_slice(&events).unwrap();
    let observed: Value = serde_json::from_slice(observed_events).unwrap();
    let fields: BTreeSet<_> = ["agents", "event_id", "example", "name", "ts", "type"]
        .into_iter()
        .collect();
    assert_eq!(
        event
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect::<BTreeSet<_>>(),
        fields
    );
    assert_eq!(
        observed
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect::<BTreeSet<_>>(),
        fields
    );
    assert_eq!(event["type"], "workspace.created");
    assert_eq!(event["name"], reference["name"]);
    assert_eq!(event["agents"], reference["agents"]);
    assert_eq!(event["example"], "blank");
    for field in ["type", "name", "agents", "example"] {
        assert_eq!(
            observed[field], event[field],
            "complete initial event payload field {field}"
        );
    }
    for field in ["event_id", "ts"] {
        metadata(&event, field);
        metadata(&observed, field);
    }
    // Guard the complete unbound body before touching either header slot. Only
    // these two compact, top-level string fields can differ in this input row.
    let header = |value: &Value| {
        format!(
            "{{\"event_id\":{},\"ts\":{},",
            serde_json::to_string(&value["event_id"]).unwrap(),
            serde_json::to_string(&value["ts"]).unwrap()
        )
    };
    let old_header = header(&event);
    let new_header = header(&observed);
    let payload = events
        .strip_prefix(old_header.as_bytes())
        .expect("captured initial event header");
    let observed_payload = observed_events
        .strip_prefix(new_header.as_bytes())
        .expect("native initial event header");
    assert_fixture_bytes(
        "complete unbound initial event payload",
        observed_payload,
        payload,
    );

    let mut bindings = BTreeMap::new();
    let bound_config = replace_once(
        &config,
        format!(
            "\"created_at\": {}",
            serde_json::to_string(old_created).unwrap()
        )
        .as_bytes(),
        format!(
            "\"created_at\": {}",
            serde_json::to_string(&created).unwrap()
        )
        .as_bytes(),
    );
    bindings.insert(old_created.to_owned(), created);
    let bound_events = log_bindings(&events, observed_events, 0, &mut bindings);
    assert_eq!(bindings.len(), 3, "only three initial metadata slots");
    for entry in input {
        let fact = &actual[&entry.path];
        assert_eq!(
            (&fact.kind, fact.mode, fact.links),
            (&entry.kind, entry.mode, entry.links),
            "initial input type/mode/links {}",
            entry.path
        );
        let expected = match entry.path.as_str() {
            "coven.json" => bound_config.clone(),
            "logs/events.jsonl" => bound_events.clone(),
            _ if entry.kind == "file" => corpus.bytes(entry.blob.as_ref().unwrap(), run),
            _ if entry.kind == "link" => corpus
                .bind(entry.target.as_ref().unwrap(), run)
                .into_bytes(),
            _ => Vec::new(),
        };
        assert_fixture_bytes(
            &format!("complete native init input {}", entry.path),
            &fact.data,
            &expected,
        );
    }
    bindings
}

pub fn run(binary: &Path) {
    let corpus = Corpus::load();
    let temporary = tempdir("integration-workspace-commands-native-");
    let run = temporary.path();
    fs::create_dir(run.join("home")).unwrap();
    corpus.install(
        corpus.auxiliary["base"].as_str().unwrap(),
        &run.join("base"),
        run,
        None,
    );
    let mut tested = BTreeSet::new();
    let mut prior_order: BTreeMap<String, Streams> = BTreeMap::new();
    for row in &corpus.rows {
        if row.scenario.starts_with("offline-command-loop/") {
            continue;
        }
        let cwd = PathBuf::from(corpus.bind(&row.cwd, run));
        corpus.install(&row.input, &cwd, run, Some(&row.location));
        if row.scenario.ends_with("/root-alias") {
            let alias = PathBuf::from(corpus.bind(&row.argv[1], run));
            assert!(alias.starts_with(run) && !alias.exists());
            symlink(&cwd, alias).unwrap();
        }
        let lock = if row.scenario.starts_with("reads-no-lock-no-writes/") {
            Some(flock(&cwd.join("state/.workspace.lock")))
        } else {
            None
        };
        let result = check_row(&corpus, row, binary, run, false, &mut BTreeMap::new());
        drop(lock);
        if row.scenario.starts_with("preflight-order/")
            || row.scenario.starts_with("semantic-before-load/")
        {
            if let Some(prior) = prior_order.remove(&row.scenario) {
                assert_eq!(result, prior, "first fault precedence");
            } else {
                prior_order.insert(row.scenario.clone(), result);
            }
        }
        if row.scenario.starts_with("corrupt-log-effects/goal/") {
            assert!(
                fs::read(cwd.join("dashboard.md"))
                    .unwrap()
                    .windows(3)
                    .any(|s| s == b"new")
            );
        }
        tested.insert(row.scenario.clone());
    }
    assert!(prior_order.is_empty());
    let loop_rows: Vec<_> = corpus
        .rows
        .iter()
        .filter(|r| r.scenario.starts_with("offline-command-loop/"))
        .collect();
    assert_eq!(loop_rows.len(), 10);
    let cwd = PathBuf::from(corpus.bind(&loop_rows[0].cwd, run));
    let init = Process::spawn(
        command(binary, run, run).args([
            "init",
            cwd.to_str().unwrap(),
            "--blank",
            "--agents",
            "worker,other",
        ]),
        run,
    )
    .finish();
    assert_eq!(init.code, 0, "native init loop: {:?}", init.err);
    let mut bindings = loop_init_bindings(&corpus, loop_rows[0], &cwd, run);
    for (index, row) in loop_rows.iter().enumerate() {
        if index == 5 {
            let tasks = corpus.trees[&loop_rows[4].output]
                .iter()
                .find(|e| e.path == "state/tasks.json")
                .unwrap();
            let source = corpus.bytes(tasks.blob.as_ref().unwrap(), run);
            assert_eq!(
                fs::read(cwd.join("state/tasks.json")).unwrap(),
                source,
                "complete snapshot input guard"
            );
            let revision = format!("tasks-sha256:{}", sha(&source));
            let imported = Process::spawn(
                command(binary, run, &cwd).args([
                    "state",
                    "import-tasks",
                    cwd.to_str().unwrap(),
                    "--expect-revision",
                    &revision,
                    "--json",
                ]),
                run,
            )
            .finish();
            assert_eq!(imported.code, 0, "native import loop: {:?}", imported.err);
        }
        check_row(&corpus, row, binary, run, true, &mut bindings);
    }
    tested.insert(loop_rows[0].scenario.clone());
    for holder in ["goal", "message", "status", "task"] {
        mixed(&corpus, binary, run, holder);
        tested.insert(format!("mixed-flock-writers/{holder}"));
    }
    for kind in ["events", "messages"] {
        broken_stdout(&corpus, binary, run, kind);
        tested.insert(format!("native-stdout-io/{kind}"));
    }
    assert_eq!(
        tested,
        corpus
            .scenarios
            .iter()
            .map(|s| s["id"].as_str().unwrap().to_owned())
            .collect()
    );
    println!(
        "workspace_command_cases=348 operations=373 categories={:?}",
        corpus.counts
    );
}

pub fn flock(path: &Path) -> File {
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(path)
        .unwrap();
    assert_eq!(unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) }, 0);
    file
}

pub fn wait_open(process: &mut Process, path: &Path) {
    #[cfg(target_os = "linux")]
    {
        let expected = fs::metadata(path).unwrap();
        let deadline = Instant::now() + Duration::from_secs(4);
        loop {
            assert!(process.pending(), "CLI exited before lock admission");
            let opened = fs::read_dir(format!("/proc/{}/fd", process.id()))
                .unwrap()
                .any(|entry| {
                    entry
                        .ok()
                        .and_then(|entry| fs::metadata(entry.path()).ok())
                        .is_some_and(|m| m.dev() == expected.dev() && m.ino() == expected.ino())
                });
            if opened {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "CLI never opened the independently held inode"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = path;
        std::thread::sleep(Duration::from_millis(80));
        assert!(process.pending());
    }
}

pub fn os_holder_entry() {
    let path = std::env::var_os("INTEGRATION_WORKSPACE_HOLD")
        .expect("self-exec holder requires an owned fixture");
    let path = PathBuf::from(path);
    let _held = flock(&path);
    fs::write(
        std::env::var_os("INTEGRATION_WORKSPACE_ENTERED").unwrap(),
        b"held",
    )
    .unwrap();
    let release = PathBuf::from(std::env::var_os("INTEGRATION_WORKSPACE_RELEASE").unwrap());
    let deadline = Instant::now() + Duration::from_secs(12);
    while !release.exists() {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn mixed(corpus: &Corpus, binary: &Path, run: &Path, holder: &str) {
    let setup = &corpus.auxiliary[holder];
    let cwd = PathBuf::from(corpus.bind(setup["cwd"].as_str().unwrap(), run));
    corpus.install(setup["input"].as_str().unwrap(), &cwd, run, None);
    let before = files(&cwd);
    let entered = run.join(format!("entered-{holder}"));
    let release = run.join(format!("release-{holder}"));
    let mut owner_command = Command::new(std::env::current_exe().unwrap());
    owner_command
        .env_clear()
        .env("PATH", "")
        .env("HOME", run.join("home"))
        .env("TMPDIR", run)
        .args([
            "--exact",
            "integration_workspace_commands_os_holder",
            "--ignored",
            "--nocapture",
        ])
        .env(
            "INTEGRATION_WORKSPACE_HOLD",
            cwd.join("state/.workspace.lock"),
        )
        .env("INTEGRATION_WORKSPACE_ENTERED", &entered)
        .env("INTEGRATION_WORKSPACE_RELEASE", &release);
    let mut owner = Process::spawn(&mut owner_command, run);
    let deadline = Instant::now() + Duration::from_secs(5);
    while !entered.exists() {
        assert!(owner.pending() && Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(5));
    }
    let mut children = Vec::new();
    for kind in [holder, "message", "goal", "status"] {
        let args = if kind == "task" {
            vec!["task", "add", cwd.to_str().unwrap(), "mixed task", "--json"]
        } else if kind == "message" {
            vec![kind, cwd.to_str().unwrap(), "mixed", "recipient"]
        } else if kind == "goal" {
            vec![kind, cwd.to_str().unwrap(), "mixed goal"]
        } else {
            vec![kind, cwd.to_str().unwrap()]
        };
        let mut command = command(binary, run, &cwd);
        command.args(args);
        if kind == "message" {
            command.arg(format!("body {}", corpus.literal));
        }
        children.push(Process::spawn(&mut command, run));
    }
    std::thread::sleep(Duration::from_millis(80));
    for child in &mut children {
        wait_open(child, &cwd.join("state/.workspace.lock"));
    }
    assert!(
        children.iter_mut().all(Process::pending),
        "native writer bypassed independent flock"
    );
    assert_eq!(files(&cwd), before, "blocked native writers had effects");
    fs::write(&release, b"release").unwrap();
    assert_eq!(owner.finish().code, 0);
    for child in children {
        let result = child.finish();
        assert_eq!(result.code, 0, "{:?}", result.err);
    }
    let after = files(&cwd);
    assert_eq!(
        after["state/.workspace.lock"],
        before["state/.workspace.lock"]
    );
    let rows = |name: &str| -> Vec<Value> {
        let raw = &after[name].data;
        assert!(raw.ends_with(b"\n"));
        raw.split(|b| *b == b'\n')
            .filter(|s| !s.is_empty())
            .map(|s| {
                let v: Value = serde_json::from_slice(s).unwrap();
                assert!(v.is_object());
                v
            })
            .collect()
    };
    let messages = rows("logs/messages.jsonl");
    let events = rows("logs/events.jsonl");
    assert_eq!(
        messages[0],
        serde_json::json!({"ts":"old","from":"old","to":"old","body":"old"})
    );
    assert_eq!(messages.len() - 1, if holder == "message" { 2 } else { 1 });
    assert_eq!(
        events
            .iter()
            .filter(|e| e["type"] == "message.sent")
            .count(),
        messages.len() - 1
    );
    assert_eq!(
        events
            .iter()
            .filter(|e| e["type"] == "goal.updated")
            .count(),
        if holder == "goal" { 2 } else { 1 }
    );
    for row in &messages[1..] {
        assert_eq!(row["body"], format!("body {}", corpus.literal));
    }
    for name in ["logs/events.jsonl", "logs/messages.jsonl"] {
        assert_eq!(before[name].inode, after[name].inode);
        assert!(after[name].data.starts_with(&before[name].data));
    }
    assert_eq!(
        after["dashboard.md"].data,
        corpus.bytes(setup["dashboard"].as_str().unwrap(), run)
    );
    // Native-first SDK guard versus independent nonblocking OS contender.
    let lock = coven::storage::WorkspaceGuard::acquire(&cwd, Duration::from_secs(2)).unwrap();
    let contender = OpenOptions::new()
        .read(true)
        .write(true)
        .open(cwd.join("state/.workspace.lock"))
        .unwrap();
    assert_eq!(
        unsafe { libc::flock(contender.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) },
        -1
    );
    assert!(matches!(
        std::io::Error::last_os_error().raw_os_error(),
        Some(libc::EWOULDBLOCK)
    ));
    let mut waiter = Process::spawn(
        command(binary, run, &cwd).args(["status", cwd.to_str().unwrap()]),
        run,
    );
    wait_open(&mut waiter, &cwd.join("state/.workspace.lock"));
    assert!(waiter.pending());
    drop(lock);
    assert_eq!(waiter.finish().code, 0);
    assert_eq!(
        unsafe { libc::flock(contender.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) },
        0
    );
    drop(contender);
    fs::remove_file(&entered).unwrap();
    fs::remove_file(&release).unwrap();
    let mut owner = Process::spawn(&mut owner_command, run);
    let deadline = Instant::now() + Duration::from_secs(5);
    while !entered.exists() {
        assert!(owner.pending() && Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(5));
    }
    let mut waiter = Process::spawn(
        command(binary, run, &cwd).args(["status", cwd.to_str().unwrap()]),
        run,
    );
    wait_open(&mut waiter, &cwd.join("state/.workspace.lock"));
    assert!(waiter.pending());
    owner.kill();
    assert_eq!(waiter.finish().code, 0);
    assert_eq!(
        files(&cwd)["state/.workspace.lock"],
        before["state/.workspace.lock"]
    );
}

fn broken_stdout(corpus: &Corpus, binary: &Path, run: &Path, kind: &str) {
    let cwd = run.join(format!("stdout-{kind}"));
    corpus.install(corpus.auxiliary["base"].as_str().unwrap(), &cwd, run, None);
    let path = cwd.join(format!("logs/{kind}.jsonl"));
    fs::write(&path, b"tail").unwrap();
    let before = files(&cwd);
    let result = Process::spawn(
        command(binary, run, &cwd).args([kind, cwd.to_str().unwrap(), "--raw"]),
        run,
    )
    .finish();
    assert_eq!(
        result,
        Streams {
            code: 0,
            out: b"tail".to_vec(),
            err: Vec::new()
        }
    );
    assert_eq!(files(&cwd), before);
    let mut descriptors = [0; 2];
    assert_eq!(unsafe { libc::pipe(descriptors.as_mut_ptr()) }, 0);
    unsafe {
        libc::close(descriptors[0]);
    }
    let writer = unsafe { File::from_raw_fd(descriptors[1]) };
    let err = tempfile::NamedTempFile::new_in(run).unwrap();
    let mut command = command(binary, run, &cwd);
    command
        .args([kind, cwd.to_str().unwrap(), "--raw"])
        .stdout(writer)
        .stderr(err.reopen().unwrap())
        .stdin(Stdio::null())
        .process_group(0);
    let mut child = command.spawn().unwrap();
    let deadline = Instant::now() + Duration::from_secs(12);
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if Instant::now() >= deadline {
            unsafe {
                libc::kill(-(child.id() as i32), libc::SIGKILL);
            }
            child.wait().unwrap();
            panic!("closed stdout deadline");
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    assert_eq!(
        status.code(),
        Some(1),
        "closed pipe must fail, not SIGPIPE or success"
    );
    let diagnostic = fs::read(err.path()).unwrap();
    assert!(diagnostic.len() <= 4096);
    std::str::from_utf8(&diagnostic).unwrap();
    assert_eq!(fs::read(path).unwrap(), b"tail");
    assert_eq!(files(&cwd), before);
}
