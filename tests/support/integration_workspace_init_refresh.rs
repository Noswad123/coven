//! Complete historical command/tree observations. Expected bytes originate only
//! in the pinned Python capture; native commands provide metadata bindings only.
#![allow(dead_code)]
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::Deserialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::CString,
    fs,
    io::Read,
    os::fd::AsRawFd,
    os::unix::{
        fs::{MetadataExt, PermissionsExt, symlink},
        process::CommandExt,
    },
    path::{Component, Path, PathBuf},
    process::{Child, Command, Output, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const PIN: &str = "a6ab8bfa27a069e21bb6126c1a40f453b5dae252";

pub fn sha(raw: &[u8]) -> String {
    format!("{:x}", Sha256::digest(raw))
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Entry {
    pub path: String,
    pub kind: String,
    pub mode: u32,
    pub blob: Option<String>,
    pub target: Option<String>,
    pub hardlink: Option<String>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Blob {
    length: usize,
    base64: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Relation {
    same_inode: bool,
    same_mtime: bool,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Row {
    pub id: String,
    pub scenario: String,
    pub scope: String,
    pub cwd: String,
    pub argv: Vec<String>,
    pub input: String,
    pub output: String,
    streams: (i32, String, String),
    stdout_sha256: String,
    stderr_sha256: String,
    relations: BTreeMap<String, Relation>,
    pub environment: BTreeMap<String, String>,
    pub umask: u32,
    pub limited: bool,
    semantic: Option<String>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    category: String,
    label: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Template {
    workspace: String,
    utf8: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Source {
    schema_version: u32,
    historical_commit: String,
    kind: String,
    manifest: Vec<Manifest>,
    counts: BTreeMap<String, usize>,
    rows: Vec<Row>,
    trees: BTreeMap<String, String>,
    blobs: BTreeMap<String, Blob>,
    metadata_providers: Vec<String>,
    templates: BTreeMap<String, Template>,
    original_failures: Vec<String>,
}
pub struct Corpus {
    pub rows: Vec<Row>,
    trees: BTreeMap<String, Vec<Entry>>,
    blobs: BTreeMap<String, Vec<u8>>,
    pub counts: BTreeMap<String, usize>,
    pub kind: String,
    templates: BTreeMap<String, Template>,
}

pub fn tempdir() -> tempfile::TempDir {
    let base = std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").unwrap()).join(".cache"))
        .join("agent-test-runs")
        .canonicalize()
        .unwrap();
    assert!(!base.starts_with("/tmp") && !base.starts_with("/dev/shm"));
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::ffi::OsStrExt;
        let name = CString::new(base.as_os_str().as_bytes()).unwrap();
        let mut stat = std::mem::MaybeUninit::<libc::statfs>::uninit();
        assert_eq!(unsafe { libc::statfs(name.as_ptr(), stat.as_mut_ptr()) }, 0);
        let stat = unsafe { stat.assume_init() };
        assert_ne!(stat.f_type, libc::TMPFS_MAGIC);
        assert!(u128::from(stat.f_bavail) * stat.f_bsize as u128 > 256 * 1024 * 1024);
    }
    tempfile::Builder::new()
        .prefix("integration-init-refresh-")
        .tempdir_in(base)
        .unwrap()
}

pub fn bound(text: &str, root: &Path) -> String {
    text.replace("@ROOT@", root.to_str().unwrap())
}
fn replace(raw: &[u8], old: &[u8], new: &[u8]) -> Vec<u8> {
    assert!(!old.is_empty());
    let mut result = Vec::new();
    let mut rest = raw;
    while let Some(at) = rest.windows(old.len()).position(|v| v == old) {
        result.extend_from_slice(&rest[..at]);
        result.extend_from_slice(new);
        rest = &rest[at + old.len()..];
    }
    result.extend_from_slice(rest);
    result
}
fn substitute(raw: &[u8], bindings: &BTreeMap<String, String>) -> Vec<u8> {
    let mut result = raw.to_vec();
    for (a, b) in bindings {
        if (a.len() == 25 || a.len() == 32) && a.ends_with("+00:00") && a.as_bytes()[10] == b'T' {
            result = slots(&result, &["created_at", "updated_at", "ts"], a, b);
        } else if a.len() == 36
            && a.bytes().filter(|b| *b == b'-').count() == 4
            && a.as_bytes()[14] == b'4'
        {
            result = slots(&result, &["event_id", "mutation_id"], a, b);
        } else {
            result = replace(&result, a.as_bytes(), b.as_bytes());
        }
    }
    result
}
fn slots(raw: &[u8], fields: &[&str], old: &str, new: &str) -> Vec<u8> {
    let mut result = raw.to_vec();
    for field in fields {
        let key = format!("\"{field}\"").into_bytes();
        let mut cursor = 0;
        while cursor + key.len() <= result.len() {
            let Some(relative) = result[cursor..]
                .windows(key.len())
                .position(|v| v == key.as_slice())
            else {
                break;
            };
            let at = cursor + relative;
            cursor = at + key.len();
            if at > 0 && result[at - 1] == b'\\' {
                continue;
            }
            let mut value = cursor;
            while result.get(value).is_some_and(u8::is_ascii_whitespace) {
                value += 1;
            }
            if result.get(value) != Some(&b':') {
                continue;
            }
            value += 1;
            while result.get(value).is_some_and(u8::is_ascii_whitespace) {
                value += 1;
            }
            let expected = serde_json::to_vec(old).unwrap();
            if result.get(value..value + expected.len()) != Some(expected.as_slice()) {
                continue;
            }
            let replacement = serde_json::to_vec(new).unwrap();
            result.splice(value..value + expected.len(), replacement.iter().copied());
            cursor = value + replacement.len();
        }
    }
    result
}
fn relative(name: &str) {
    assert!(!name.is_empty());
    assert!(
        Path::new(name)
            .components()
            .all(|p| matches!(p, Component::Normal(_)))
    );
}

impl Corpus {
    pub fn load(kind: &str) -> Self {
        let (raw, proof, proof_hash): (&[u8], &[u8], &str) = match kind {
            "init" => (
                include_bytes!("../retirement/fixtures/integration_init_refresh_init.json"),
                include_bytes!(
                    "../retirement/fixtures/integration_init_refresh_init_provenance.json"
                ),
                "716889bee3cc6d61ef4b1ae7d95c315992c874aa345d068e1b44424b98178c58",
            ),
            "refresh" => (
                include_bytes!("../retirement/fixtures/integration_init_refresh_refresh.json"),
                include_bytes!(
                    "../retirement/fixtures/integration_init_refresh_refresh_provenance.json"
                ),
                "8adbd3c68f87961a69c1f568c62cbda402b9140586eac159ce3fc9fa45f45517",
            ),
            _ => panic!("unknown corpus"),
        };
        assert_eq!(sha(proof), proof_hash);
        let proof: Value = serde_json::from_slice(proof).unwrap();
        assert_eq!(proof["historical_commit"], PIN);
        assert_eq!(proof["corpus_sha256"], sha(raw));
        assert_eq!(proof["runner_source_count"], 25);
        assert_eq!(
            proof["source_sha256"]
                .as_object()
                .unwrap()
                .keys()
                .filter(|name| name.starts_with("runner/") && name.ends_with(".py"))
                .count(),
            25
        );
        assert_eq!(
            proof["original_scenario_count"],
            if kind == "init" { 209 } else { 191 }
        );
        assert_eq!(
            proof["native_scenario_count"],
            if kind == "init" { 215 } else { 208 }
        );
        assert_eq!(proof["repeat_capture_equal"], true);
        assert_eq!(proof["business_logic_patches"], serde_json::json!([]));
        assert_eq!(proof["interpreter"]["isolated"], true);
        assert_eq!(proof["interpreter"]["bytecode"], false);
        let source: Source = serde_json::from_slice(raw).unwrap();
        assert_eq!(source.schema_version, 1);
        assert_eq!(source.historical_commit, PIN);
        assert_eq!(source.kind, kind);
        assert!(source.original_failures.is_empty());
        assert!(!source.metadata_providers.is_empty());
        assert_eq!(
            source
                .rows
                .iter()
                .map(|r| Value::String(r.id.clone()))
                .collect::<Vec<_>>(),
            proof["row_ids"].as_array().unwrap().clone()
        );
        let mut counts = BTreeMap::new();
        let mut scenarios = BTreeSet::new();
        for item in &source.manifest {
            *counts.entry(item.category.clone()).or_insert(0usize) += 1;
            assert!(scenarios.insert(format!("{}/{}", item.category, item.label)));
        }
        assert_eq!(counts, source.counts);
        assert_eq!(serde_json::to_value(&counts).unwrap(), proof["counts"]);
        let expected: BTreeMap<String, usize> = if kind == "init" {
            [
                ("seed-bytes", 31),
                ("resolution", 6),
                ("root-labels", 5),
                ("preservation", 1),
                ("modes", 4),
                ("offline", 1),
                ("environment", 7),
                ("reserved", 104),
                ("semantic-no-effects", 14),
                ("parser-no-effects", 23),
                ("parser-negative", 2),
                ("parser-terminator", 1),
                ("resolution-edges", 4),
                ("reserved-order", 1),
                ("example-policy", 1),
                ("partial-write", 1),
                ("normalization", 3),
            ]
            .into_iter()
            .map(|(k, v)| (k.into(), v))
            .collect()
        } else {
            [
                ("inspect", 14),
                ("import", 8),
                ("repair", 12),
                ("pending", 8),
                ("parser", 8),
                ("recovery-preflight", 27),
                ("import-preflight", 9),
                ("unsafe-projection", 3),
                ("diagnostic-preflight", 12),
                ("ordered-load", 10),
                ("abort-narrow-content", 4),
                ("snapshot-pin-only", 3),
                ("authority-no-fallback", 4),
                ("pending-artifacts", 4),
                ("invalid-source", 5),
                ("end-to-end", 1),
                ("refresh", 30),
                ("refresh-command-data", 4),
                ("refresh-log-fields", 14),
                ("refresh-preflight", 5),
                ("runtime-control", 6),
                ("native-profile", 1),
            ]
            .into_iter()
            .map(|(k, v)| (k.into(), v))
            .collect()
        };
        assert_eq!(counts, expected);
        let mut row_ids = BTreeSet::new();
        for row in &source.rows {
            assert!(row_ids.insert(&row.id));
            assert!(scenarios.contains(&row.scenario));
            assert_eq!(sha(row.streams.1.as_bytes()), row.stdout_sha256);
            assert_eq!(sha(row.streams.2.as_bytes()), row.stderr_sha256);
        }
        let blobs = source
            .blobs
            .into_iter()
            .map(|(hash, b)| {
                let bytes = STANDARD.decode(&b.base64).unwrap();
                assert_eq!(STANDARD.encode(&bytes), b.base64);
                assert_eq!(bytes.len(), b.length);
                assert_eq!(sha(&bytes), hash);
                (hash, bytes)
            })
            .collect::<BTreeMap<_, _>>();
        let trees = source
            .trees
            .into_iter()
            .map(|(hash, text)| {
                assert_eq!(sha(text.as_bytes()), hash);
                let entries: Vec<Entry> = serde_json::from_str(&text).unwrap();
                let mut paths = BTreeSet::new();
                for entry in &entries {
                    relative(&entry.path);
                    assert!(paths.insert(&entry.path));
                    if let Some(blob) = &entry.blob {
                        assert!(blobs.contains_key(blob));
                    }
                }
                (hash, entries)
            })
            .collect();
        Self {
            rows: source.rows,
            trees,
            blobs,
            counts,
            kind: kind.into(),
            templates: source.templates,
        }
    }
    pub fn template(&self, key: &str, root: &Path, workspace: &Path) -> Vec<u8> {
        let template = &self.templates[key];
        rebind_path(
            bound(&template.utf8, root).as_bytes(),
            &PathBuf::from(bound(&template.workspace, root)),
            workspace,
        )
    }
    pub fn entries(&self, key: &str) -> &[Entry] {
        &self.trees[key]
    }
    pub fn bytes(&self, entry: &Entry, root: &Path) -> Vec<u8> {
        replace(
            &self.blobs[entry.blob.as_ref().unwrap()],
            b"@ROOT@",
            root.to_str().unwrap().as_bytes(),
        )
    }
    pub fn materialize(&self, row: &Row, root: &Path) -> PathBuf {
        let scope = PathBuf::from(bound(&row.scope, root));
        fs::create_dir_all(&scope).unwrap();
        for entry in self.entries(&row.input) {
            let path = scope.join(&entry.path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            match entry.kind.as_str() {
                "dir" => {
                    fs::create_dir_all(&path).unwrap();
                }
                "file" => {
                    if let Some(first) = &entry.hardlink {
                        if first != &entry.path {
                            fs::hard_link(scope.join(first), &path).unwrap();
                        } else {
                            fs::write(&path, self.bytes(entry, root)).unwrap();
                        }
                    } else {
                        fs::write(&path, self.bytes(entry, root)).unwrap();
                    }
                }
                "link" => {
                    symlink(bound(entry.target.as_ref().unwrap(), root), &path).unwrap();
                }
                "fifo" => {
                    use std::os::unix::ffi::OsStrExt;
                    let path = CString::new(path.as_os_str().as_bytes()).unwrap();
                    assert_eq!(
                        unsafe { libc::mkfifo(path.as_ptr(), entry.mode as libc::mode_t) },
                        0
                    );
                }
                _ => panic!("unknown fixture entry"),
            }
            if entry.kind != "link" {
                fs::set_permissions(&path, fs::Permissions::from_mode(entry.mode)).unwrap();
            }
        }
        fs::create_dir_all(root.join("home")).unwrap();
        fs::create_dir_all(PathBuf::from(bound(&row.cwd, root))).unwrap();
        // Root itself is not part of Python's rglob inventory. Preserve the SGID
        // precondition for the one explicit inherited-mode scenario.
        if row.scenario == "modes/sgid" {
            fs::set_permissions(scope.join("workspace"), fs::Permissions::from_mode(0o2775))
                .unwrap();
        }
        // Only these two exact OS-stat metadata slots are rebound in captured
        // runtime-control inputs. No actual authority value is copied.
        for entry in self.entries(&row.input) {
            if entry.path.ends_with("state/runtime-launch-control.json") {
                self.bind_location(&scope.join(&entry.path));
            }
        }
        scope
    }
    fn bind_location(&self, path: &Path) {
        let raw = fs::read(path).unwrap();
        let Ok(value) = serde_json::from_slice::<Value>(&raw) else {
            return;
        };
        let Some(location) = value.get("location") else {
            return;
        };
        if location["device"] != 77112233 || location["inode"] != 88112233 {
            return;
        }
        let metadata = fs::metadata(location["root"].as_str().unwrap()).unwrap();
        let raw = replace(&raw, b"77112233", metadata.dev().to_string().as_bytes());
        let raw = replace(&raw, b"88112233", metadata.ino().to_string().as_bytes());
        fs::write(path, raw).unwrap();
    }
    pub fn run(&self, row: &Row, root: &Path) {
        let scope = self.materialize(row, root);
        let before = snapshot(&scope);
        let argv: Vec<_> = row.argv.iter().map(|a| bound(a, root)).collect();
        let mut env: BTreeMap<String, String> = row
            .environment
            .iter()
            .map(|(k, v)| (k.clone(), bound(v, root)))
            .collect();
        if row.scenario == "native-profile/canonical default command"
            || row.scenario.starts_with("offline/")
        {
            env.remove("COVEN_COMMAND");
        }
        let output = cli(
            &argv,
            &PathBuf::from(bound(&row.cwd, root)),
            &env,
            row.umask,
            row.limited,
        );
        assert_eq!(
            output.status.code(),
            Some(row.streams.0),
            "{}: {:?}",
            row.id,
            output
        );
        if row.streams.0 != 0 {
            assert!(output.stdout.is_empty(), "{}", row.id);
            assert!(!output.stderr.is_empty(), "{}", row.id);
            if let Some(pattern) = &row.semantic {
                semantic(pattern, &String::from_utf8_lossy(&output.stderr));
            }
            if row.scenario == "reserved-order/all names" {
                semantic(
                    "reserved|existing|refus",
                    &String::from_utf8_lossy(&output.stderr),
                );
            }
        } else {
            assert!(output.stderr.is_empty(), "{}: {:?}", row.id, output);
        }
        let mut bindings = BTreeMap::from([("@ROOT@".into(), root.to_str().unwrap().into())]);
        let mut expected: BTreeMap<String, (Entry, Vec<u8>)> = self
            .entries(&row.output)
            .iter()
            .map(|e| {
                (
                    e.path.clone(),
                    (
                        e.clone(),
                        e.blob
                            .as_ref()
                            .map(|_| self.bytes(e, root))
                            .unwrap_or_default(),
                    ),
                )
            })
            .collect();
        if self.kind == "init"
            && row.argv[0] == "init"
            && row.streams.0 == 0
            && row
                .environment
                .get("COVEN_COMMAND")
                .is_some_and(String::is_empty)
        {
            // Original native acceptance explicitly replayed this one empty-env
            // case with Python COVEN_COMMAND=coven. Bind only that captured CLI
            // template constant, not arbitrary shell text or actual output.
            let (_, (_, raw)) = expected
                .iter()
                .find(|(name, _)| name.ends_with("tmux/coven.toml"))
                .unwrap();
            let value: toml::Value = toml::from_str(std::str::from_utf8(raw).unwrap()).unwrap();
            let panes = value["sessions"][0]["windows"][0]["panes"]
                .as_array()
                .unwrap();
            let event = panes
                .iter()
                .find(|pane| pane["title"].as_str() == Some("events"))
                .unwrap();
            let old = event["command"]
                .as_str()
                .unwrap()
                .strip_prefix("while true; do clear; ")
                .unwrap()
                .strip_suffix(" events; sleep 2; done")
                .unwrap();
            assert!(
                Path::new(old).is_absolute()
                    && old.ends_with("/bin/coven")
                    && !old.chars().any(char::is_whitespace)
            );
            for (_, raw) in expected.values_mut() {
                *raw = replace(raw, old.as_bytes(), b"coven");
            }
        }
        // Slot/type guarded bindings. An old metadata literal present in input
        // cannot become a fresh-result binding; frozen receipts remain opaque.
        let inputs: Vec<_> = self
            .entries(&row.input)
            .iter()
            .filter(|e| e.blob.is_some())
            .map(|e| self.bytes(e, root))
            .collect();
        if row.streams.0 == 0 {
            if let (Ok(a), Ok(b)) = (
                serde_json::from_str::<Value>(&bound(&row.streams.1, root)),
                serde_json::from_slice::<Value>(&output.stdout),
            ) {
                result_bindings(&a, &b, &inputs, &mut bindings);
            }
            for (name, (entry, raw)) in &expected {
                if entry.kind != "file" {
                    continue;
                }
                let path = scope.join(name);
                if name.ends_with("coven.json") && row.argv[0] == "init" {
                    let a: Value = serde_json::from_slice(raw).unwrap();
                    let b: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
                    metadata(
                        &a["created_at"],
                        &b["created_at"],
                        "clock",
                        &inputs,
                        &mut bindings,
                    );
                } else if name.ends_with("state/tasks.json") && row.argv[0] == "init" {
                    let a: Value = serde_json::from_slice(raw).unwrap();
                    let b: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
                    assert_eq!(a.as_array().unwrap().len(), b.as_array().unwrap().len());
                    for (a, b) in a.as_array().unwrap().iter().zip(b.as_array().unwrap()) {
                        for key in ["created_at", "updated_at"] {
                            metadata(&a[key], &b[key], "clock", &inputs, &mut bindings);
                        }
                    }
                } else if name.ends_with("logs/events.jsonl") {
                    let original = self
                        .entries(&row.input)
                        .iter()
                        .find(|e| e.path == *name)
                        .map(|e| self.bytes(e, root))
                        .unwrap_or_default();
                    let actual = fs::read(path).unwrap();
                    assert!(
                        actual.starts_with(&original),
                        "existing event prefix: {}",
                        row.id
                    );
                    let old_lines = raw[original.len()..]
                        .split(|b| *b == b'\n')
                        .filter(|s| !s.is_empty());
                    let new_lines: Vec<_> = actual[original.len()..]
                        .split(|b| *b == b'\n')
                        .filter(|s| !s.is_empty())
                        .collect();
                    assert_eq!(old_lines.clone().count(), new_lines.len());
                    let mut ids = BTreeSet::new();
                    for (a, b) in old_lines.zip(new_lines) {
                        let a: Value = serde_json::from_slice(a).unwrap();
                        let b: Value = serde_json::from_slice(b).unwrap();
                        assert!(ids.insert(b["event_id"].as_str().unwrap().to_owned()));
                        metadata(
                            &a["event_id"],
                            &b["event_id"],
                            "uuid",
                            &inputs,
                            &mut bindings,
                        );
                        metadata(&a["ts"], &b["ts"], "clock", &inputs, &mut bindings);
                    }
                }
            }
        }
        // Recompute expected protocol dependencies from captured payload bytes,
        // not the native encoder and never from actual revisions/digests.
        for _ in 0..8 {
            let old = bindings.clone();
            for (name, (_, raw)) in &expected {
                let mut changed = substitute(raw, &bindings);
                if name.ends_with(".frame") && changed != *raw {
                    let mut frame: Value = serde_json::from_slice(&changed).unwrap();
                    let payload = serde_json::to_vec(&frame["payload"]).unwrap();
                    frame["length"] = Value::from(payload.len());
                    frame["sha256"] = Value::String(sha(&payload));
                    changed = serde_json::to_vec(&frame).unwrap();
                    changed.push(b'\n');
                }
                if changed != *raw {
                    bindings.insert(sha(raw), sha(&changed));
                    if name.ends_with("state/tasks.json") {
                        if let (Ok(a), Ok(b)) = (
                            serde_json::from_slice::<Value>(raw),
                            serde_json::from_slice::<Value>(&changed),
                        ) {
                            bindings.insert(
                                sha(&serde_json::to_vec(&a).unwrap()),
                                sha(&serde_json::to_vec(&b).unwrap()),
                            );
                        }
                    }
                }
            }
            if bindings == old {
                break;
            }
        }
        for (name, (_, raw)) in &mut expected {
            let original = raw.clone();
            *raw = substitute(raw, &bindings);
            if name.ends_with(".frame") && *raw != original {
                let mut value: Value = serde_json::from_slice(raw).unwrap();
                let payload = serde_json::to_vec(&value["payload"]).unwrap();
                value["length"] = Value::from(payload.len());
                value["sha256"] = Value::String(sha(&payload));
                *raw = serde_json::to_vec(&value).unwrap();
                raw.push(b'\n');
            }
        }
        // Init captures the enclosing case directory; refresh captures the
        // workspace itself. Bind only this import's three new SDK directories,
        // using the captured epoch rather than accepting an arbitrary subtree.
        let mut imported_directories = BTreeSet::new();
        if row.streams.0 == 0
            && row.argv.first().is_some_and(|arg| arg == "state")
            && row.argv.get(1).is_some_and(|arg| arg == "import-tasks")
        {
            let report: Value = serde_json::from_str(&row.streams.1).unwrap();
            assert_eq!(report["outcome"], "committed", "import fixture {}", row.id);
            let epoch = report["epoch_id"].as_str().unwrap();
            uuid(epoch);
            assert_eq!(epoch.len(), 32);
            let workspace = PathBuf::from(bound(&row.cwd, root));
            let relative_workspace = workspace.strip_prefix(&scope).unwrap_or_else(|_| {
                panic!(
                    "import workspace outside capture scope: {}: {} vs {}",
                    row.id,
                    workspace.display(),
                    scope.display()
                )
            });
            let ledger = relative_workspace.join("state/task-ledger");
            let selected_epoch = ledger.join(epoch);
            imported_directories.extend([
                ledger,
                selected_epoch.clone(),
                selected_epoch.join("frames"),
            ]);
        }
        let mut expected = expected
            .into_iter()
            .map(|(name, (mut e, raw))| {
                e.path = String::from_utf8(substitute(name.as_bytes(), &bindings)).unwrap();
                if e.kind == "dir"
                    && !self.entries(&row.input).iter().any(|v| v.path == name)
                    && (imported_directories.contains(Path::new(&name))
                        || name == "state/task-recovery"
                        || name.starts_with("state/task-recovery/"))
                {
                    let parent = scope.join(&e.path).parent().unwrap().to_path_buf();
                    e.mode = (0o700 & !row.umask) | (fs::metadata(parent).unwrap().mode() & 0o2000);
                }
                (e.path.clone(), (e, raw))
            })
            .collect::<BTreeMap<_, _>>();
        let mut after = snapshot(&scope);
        // These exact original reject(..., lock=True) scopes permit creation
        // or absence of a new lock, but never replacement of an existing one.
        let optional_lock = self.kind == "refresh"
            && row.streams.0 != 0
            && [
                "recovery-preflight/",
                "unsafe-projection/",
                "pending-artifacts/",
                "end-to-end/",
            ]
            .iter()
            .any(|prefix| row.scenario.starts_with(prefix))
            && !before.contains_key("state/.workspace.lock");
        if optional_lock {
            expected.remove("state/.workspace.lock");
            if let Some(lock) = after.remove("state/.workspace.lock") {
                assert_eq!(
                    (
                        lock.kind.as_str(),
                        lock.mode,
                        lock.bytes.as_slice(),
                        lock.nlink
                    ),
                    ("file", 0o600, b"".as_slice(), 1)
                );
            }
        }
        assert_eq!(
            after.keys().collect::<Vec<_>>(),
            expected.keys().collect::<Vec<_>>(),
            "namespace: {}",
            row.id
        );
        for (name, (entry, mut raw)) in expected {
            let actual = &after[&name];
            assert_eq!(
                (actual.kind.as_str(), actual.mode),
                (entry.kind.as_str(), entry.mode),
                "type/mode {}: {} (actual={:04o}, expected={:04o}, scope={}, argv={:?})",
                row.id,
                name,
                actual.mode,
                entry.mode,
                scope.display(),
                argv
            );
            if let (Some(relation), Some(previous)) = (row.relations.get(&name), before.get(&name))
            {
                assert_eq!(
                    actual.inode == previous.inode,
                    relation.same_inode,
                    "inode {}: {}",
                    row.id,
                    name
                );
                if entry.kind == "file" && relation.same_mtime {
                    assert_eq!(actual.mtime, previous.mtime, "mtime {}: {}", row.id, name);
                }
            }
            if let Some(archived) = name.strip_prefix("state/task-ledger-aborted-") {
                let previous_name = archived.split_once('/').map_or_else(
                    || "state/task-ledger".into(),
                    |(_, tail)| format!("state/task-ledger/{tail}"),
                );
                let previous = &before[&previous_name];
                assert_eq!(
                    (actual.device, actual.inode, actual.mtime),
                    (previous.device, previous.inode, previous.mtime),
                    "archive must rename original artifacts"
                );
            }
            if entry.kind == "file" {
                if self.kind == "init" && row.argv[0] == "init" && row.streams.0 == 0 {
                    let now = SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .unwrap()
                        .as_secs() as i64;
                    assert!(
                        (actual.mtime.0 - now).abs() < 120,
                        "initial file mtime {name}"
                    );
                }
                if name.ends_with("tmux/coven.toml")
                    && row.streams.0 == 0
                    && matches!(row.argv[0].as_str(), "init" | "refresh")
                {
                    raw = safe_manifest(&raw, &scope.join(&name), &env);
                }
                // Runtime location is a permitted input OS-stat binding only.
                if name.ends_with("state/runtime-launch-control.json") {
                    let metadata = fs::metadata(PathBuf::from(bound(&row.cwd, root))).unwrap();
                    raw = replace(&raw, b"77112233", metadata.dev().to_string().as_bytes());
                    raw = replace(&raw, b"88112233", metadata.ino().to_string().as_bytes());
                }
                assert_eq!(actual.bytes, raw, "file bytes {}: {}", row.id, name);
                assert_eq!(
                    actual.nlink,
                    entry.hardlink.as_ref().map(|_| 2).unwrap_or(1),
                    "hardlink count"
                );
            } else if entry.kind == "link" {
                assert_eq!(
                    actual.bytes,
                    bound(entry.target.as_ref().unwrap(), root).as_bytes()
                );
            }
        }
        if row.streams.0 == 0 {
            let expected = substitute(row.streams.1.as_bytes(), &bindings);
            if let (Ok(mut a), Ok(b)) = (
                serde_json::from_slice::<Value>(&expected),
                serde_json::from_slice::<Value>(&output.stdout),
            ) {
                if a.get("source_error").is_some_and(Value::is_string) {
                    assert!(b["source_error"].as_str().is_some_and(|v| !v.is_empty()));
                    a["source_error"] = b["source_error"].clone();
                }
                assert_eq!(
                    serde_json::to_vec(&a).unwrap(),
                    serde_json::to_vec(&b).unwrap(),
                    "complete report including numeric types and signed zero {}",
                    row.id
                );
                assert!(output.stdout.ends_with(b"\n"));
                if row.argv.iter().any(|a| a == "--json") {
                    assert_eq!(output.stdout.iter().filter(|b| **b == b'\n').count(), 1);
                } else {
                    let pretty = pretty_layout(&output.stdout);
                    assert_eq!(output.stdout, pretty, "pretty JSON layout");
                }
            } else {
                let expected = if row.argv[0] == "init" {
                    terminal_paths(&expected)
                } else {
                    expected
                };
                assert_eq!(output.stdout, expected, "stdout {}", row.id);
            }
        }
        if self.kind == "init"
            && row.scenario.starts_with("seed-bytes/")
            && row.argv[0] == "init"
            && row.streams.0 == 0
        {
            let config = self
                .entries(&row.output)
                .iter()
                .find(|e| e.path.ends_with("/coven.json"))
                .unwrap();
            init_lifecycle(scope.join(&config.path).parent().unwrap(), &env);
        }
    }
}

fn init_lifecycle(w: &Path, env: &BTreeMap<String, String>) {
    for _ in 0..2 {
        let before = snapshot(w);
        let out = cli(
            &vec![
                "state".into(),
                "inspect".into(),
                w.display().to_string(),
                "--json".into(),
            ],
            w,
            env,
            0o022,
            false,
        );
        assert!(out.status.success() && out.stderr.is_empty());
        let report: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(report["authority"], "snapshot-v1");
        assert_eq!(snapshot(w), before);
        let out = cli(
            &vec!["refresh".into(), w.display().to_string()],
            w,
            env,
            0o022,
            false,
        );
        assert!(out.status.success() && out.stderr.is_empty());
        let out = cli(
            &vec![
                "task".into(),
                "add".into(),
                w.display().to_string(),
                "Local interoperability".into(),
                "--json".into(),
            ],
            w,
            env,
            0o022,
            false,
        );
        assert!(out.status.success() && out.stderr.is_empty());
    }
    let source = fs::read(w.join("state/tasks.json")).unwrap();
    let out = cli(
        &vec![
            "state".into(),
            "import-tasks".into(),
            w.display().to_string(),
            "--expect-revision".into(),
            format!("tasks-sha256:{}", sha(&source)),
            "--json".into(),
        ],
        w,
        env,
        0o022,
        false,
    );
    assert!(out.status.success() && out.stderr.is_empty());
    assert_eq!(fs::read(w.join("state/tasks.json")).unwrap(), source);
    let view = coven::ledger::read(w).unwrap().unwrap();
    let before = snapshot(w);
    let out = cli(
        &vec![
            "state".into(),
            "inspect".into(),
            w.display().to_string(),
            "--json".into(),
        ],
        w,
        env,
        0o022,
        false,
    );
    assert!(out.status.success() && out.stderr.is_empty());
    let report: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(report["revision"], view.revision());
    assert_eq!(snapshot(w), before);
}

fn pretty_layout(raw: &[u8]) -> Vec<u8> {
    let mut compact = Vec::new();
    let (mut string, mut escape) = (false, false);
    let (mut string_start, mut utf8_strings, mut ascii_strings) = (0, true, true);
    for &byte in raw {
        if string {
            compact.push(byte);
            if escape {
                escape = false;
            } else if byte == b'\\' {
                escape = true;
            } else if byte == b'"' {
                string = false;
                let token = &compact[string_start..];
                let decoded: String = serde_json::from_slice(token).unwrap();
                utf8_strings &= token == serde_json::to_vec(&decoded).unwrap().as_slice();
                ascii_strings &= token == format!("\"{}\"", ascii_json(&decoded)).as_bytes();
            }
        } else if byte == b'"' {
            string = true;
            string_start = compact.len();
            compact.push(byte);
        } else if !byte.is_ascii_whitespace() {
            compact.push(byte);
        }
    }
    assert!(
        utf8_strings || ascii_strings,
        "pretty JSON must use one original canonical escaping profile"
    );
    let (mut at, mut string, mut escape) = (0, false, false);
    while at < compact.len() {
        let byte = compact[at];
        if string {
            if escape {
                escape = false;
            } else if byte == b'\\' {
                escape = true;
            } else if byte == b'"' {
                string = false;
            }
        } else if byte == b'"' {
            string = true;
        } else if byte == b'-' || byte.is_ascii_digit() {
            let end = compact[at..]
                .iter()
                .position(|b| matches!(b, b',' | b']' | b'}'))
                .map_or(compact.len(), |offset| at + offset);
            let number: Value = serde_json::from_slice(&compact[at..end]).unwrap();
            assert!(number.is_number());
            assert_eq!(
                &compact[at..end],
                serde_json::to_vec(&number).unwrap().as_slice()
            );
            at = end;
            continue;
        }
        at += 1;
    }
    let (mut string, mut escape, mut depth) = (false, false, 0usize);
    let mut result = Vec::new();
    for (at, &byte) in compact.iter().enumerate() {
        if string {
            result.push(byte);
            if escape {
                escape = false;
            } else if byte == b'\\' {
                escape = true;
            } else if byte == b'"' {
                string = false;
            }
            continue;
        }
        match byte {
            b'"' => {
                string = true;
                result.push(byte);
            }
            b'{' | b'[' => {
                result.push(byte);
                depth += 1;
                if !matches!(compact.get(at + 1), Some(b'}' | b']')) {
                    result.push(b'\n');
                    result.extend(std::iter::repeat_n(b' ', depth * 2));
                }
            }
            b'}' | b']' => {
                depth -= 1;
                if !matches!(at.checked_sub(1).map(|p| compact[p]), Some(b'{' | b'[')) {
                    result.push(b'\n');
                    result.extend(std::iter::repeat_n(b' ', depth * 2));
                }
                result.push(byte);
            }
            b',' => {
                result.extend_from_slice(b",\n");
                result.extend(std::iter::repeat_n(b' ', depth * 2));
            }
            b':' => result.extend_from_slice(b": "),
            _ => result.push(byte),
        }
    }
    result.push(b'\n');
    result
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Observed {
    pub kind: String,
    pub mode: u32,
    pub bytes: Vec<u8>,
    pub inode: u64,
    pub device: u64,
    pub mtime: (i64, i64),
    pub nlink: u64,
}
pub fn snapshot(root: &Path) -> BTreeMap<String, Observed> {
    fn walk(root: &Path, path: &Path, out: &mut BTreeMap<String, Observed>) {
        for child in fs::read_dir(path).unwrap() {
            let path = child.unwrap().path();
            let m = fs::symlink_metadata(&path).unwrap();
            let (kind, bytes) = if m.file_type().is_symlink() {
                use std::os::unix::ffi::OsStrExt;
                (
                    "link",
                    fs::read_link(&path)
                        .unwrap()
                        .as_os_str()
                        .as_bytes()
                        .to_vec(),
                )
            } else if m.is_dir() {
                ("dir", vec![])
            } else if m.is_file() {
                ("file", fs::read(&path).unwrap())
            } else {
                ("fifo", vec![])
            };
            out.insert(
                path.strip_prefix(root).unwrap().to_str().unwrap().into(),
                Observed {
                    kind: kind.into(),
                    mode: m.mode() & 0o7777,
                    bytes,
                    inode: m.ino(),
                    device: m.dev(),
                    mtime: if kind == "file" {
                        (m.mtime(), m.mtime_nsec())
                    } else {
                        (0, 0)
                    },
                    nlink: if kind == "file" { m.nlink() } else { 0 },
                },
            );
            if m.is_dir() {
                walk(root, &path, out);
            }
        }
    }
    let mut result = BTreeMap::new();
    if root.exists() {
        walk(root, root, &mut result);
    }
    result
}

struct PipeReader {
    thread: Option<std::thread::JoinHandle<()>>,
    done: mpsc::Receiver<std::io::Result<Vec<u8>>>,
    stop: Arc<AtomicBool>,
}
impl PipeReader {
    fn spawn(mut pipe: impl Read + AsRawFd + Send + 'static) -> Self {
        let flags = unsafe { libc::fcntl(pipe.as_raw_fd(), libc::F_GETFL) };
        assert!(flags >= 0);
        assert_eq!(
            unsafe { libc::fcntl(pipe.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK) },
            0
        );
        let (send, done) = mpsc::sync_channel(1);
        let stop = Arc::new(AtomicBool::new(false));
        let cancelled = stop.clone();
        let thread = std::thread::spawn(move || {
            let result = (|| {
                let mut bytes = Vec::new();
                let mut buffer = [0; 8192];
                loop {
                    if cancelled.load(Ordering::Relaxed) {
                        return Err(std::io::Error::from(std::io::ErrorKind::Interrupted));
                    }
                    match pipe.read(&mut buffer) {
                        Ok(0) => return Ok(bytes),
                        Ok(count) => bytes.extend_from_slice(&buffer[..count]),
                        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                            std::thread::sleep(Duration::from_millis(5));
                        }
                        Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                        Err(error) => return Err(error),
                    }
                }
            })();
            // Completion means the pipe itself is closed, not just read to EOF.
            drop(pipe);
            let _ = send.send(result);
        });
        Self {
            thread: Some(thread),
            done,
            stop,
        }
    }
}

pub struct Running {
    child: Option<Child>,
    group: libc::pid_t,
    out: Option<PipeReader>,
    err: Option<PipeReader>,
    deadline: Instant,
}
impl Running {
    pub fn spawn(mut command: Command) -> Self {
        let timeout = Duration::from_secs(
            if command
                .get_args()
                .next()
                .is_some_and(|arg| arg == "init" || arg == "--exact")
            {
                10
            } else {
                8
            },
        );
        let deadline = Instant::now() + timeout;
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        unsafe {
            command.pre_exec(|| {
                if libc::setsid() < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let child = command.spawn().unwrap();
        let group = child.id() as libc::pid_t;
        let mut running = Self {
            child: Some(child),
            group,
            out: None,
            err: None,
            deadline,
        };
        let out = running.child.as_mut().unwrap().stdout.take().unwrap();
        running.out = Some(PipeReader::spawn(out));
        let err = running.child.as_mut().unwrap().stderr.take().unwrap();
        running.err = Some(PipeReader::spawn(err));
        running
    }
    pub fn id(&self) -> u32 {
        self.child.as_ref().unwrap().id()
    }
    pub fn alive(&mut self) -> bool {
        self.child.as_mut().unwrap().try_wait().unwrap().is_none()
    }
    pub fn finish(mut self) -> Output {
        self.child.as_mut().unwrap().stdin.take();
        let status = loop {
            assert!(Instant::now() < self.deadline, "native CLI timeout");
            if let Some(status) = self.child.as_mut().unwrap().try_wait().unwrap() {
                break status;
            }
            std::thread::sleep(Duration::from_millis(5));
        };
        let mut streams = Vec::with_capacity(2);
        for reader in [&self.out, &self.err] {
            let bytes = reader
                .as_ref()
                .unwrap()
                .done
                .recv_timeout(self.deadline.saturating_duration_since(Instant::now()))
                .expect("native CLI pipe completion timeout or reader failure")
                .expect("read native CLI pipe");
            assert!(
                Instant::now() <= self.deadline,
                "native CLI pipe completion timeout"
            );
            streams.push(bytes);
        }
        let stderr = streams.pop().unwrap();
        let stdout = streams.pop().unwrap();
        Output {
            status,
            stdout,
            stderr,
        }
    }
}
impl Drop for Running {
    fn drop(&mut self) {
        let deadline = Instant::now() + Duration::from_secs(2);
        // Keep the group identity after try_wait has reaped its leader: an
        // inherited stdout/stderr may still belong to a live descendant.
        if unsafe { libc::kill(-self.group, libc::SIGKILL) } != 0 {
            let error = std::io::Error::last_os_error();
            if error.raw_os_error() != Some(libc::ESRCH) {
                eprintln!("cannot kill owned native CLI group {}: {error}", self.group);
            }
        }
        for reader in [&self.out, &self.err].into_iter().flatten() {
            reader.stop.store(true, Ordering::Relaxed);
        }
        if let Some(mut child) = self.child.take() {
            loop {
                match child.try_wait() {
                    Ok(Some(_)) => break,
                    Ok(None) if Instant::now() < deadline => {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    result => {
                        eprintln!(
                            "owned native CLI leader {} not reaped within cleanup deadline: {result:?}",
                            self.group
                        );
                        break;
                    }
                }
            }
        }
        for reader in [&mut self.out, &mut self.err].into_iter().flatten() {
            let _ = reader
                .done
                .recv_timeout(deadline.saturating_duration_since(Instant::now()));
            if let Some(thread) = reader.thread.take() {
                while !thread.is_finished() && Instant::now() < deadline {
                    std::thread::sleep(Duration::from_millis(5));
                }
                if !thread.is_finished() {
                    eprintln!("native CLI pipe reader did not stop within cleanup deadline");
                }
                // Pipe closure is acknowledged through done. Never let a join
                // (including thread-local teardown) extend the cleanup budget.
            }
        }
    }
}

pub fn descendant_pipe_probe() {
    let receipt = std::env::var_os("COVEN_PIPE_PID_FILE").unwrap();
    let mut ready = [0; 2];
    assert_eq!(unsafe { libc::pipe(ready.as_mut_ptr()) }, 0);
    let descendant = unsafe { libc::fork() };
    assert!(descendant >= 0);
    if descendant == 0 {
        // Only async-signal-safe libc calls after fork in the libtest process.
        unsafe {
            libc::close(ready[0]);
            let byte = [1u8];
            libc::write(ready[1], byte.as_ptr().cast(), 1);
            libc::close(ready[1]);
            libc::sleep(30);
            libc::_exit(0);
        }
    }
    unsafe {
        libc::close(ready[1]);
    }
    let mut byte = [0u8];
    assert_eq!(
        unsafe { libc::read(ready[0], byte.as_mut_ptr().cast(), 1) },
        1
    );
    unsafe {
        libc::close(ready[0]);
    }
    assert_eq!(byte, [1]);
    fs::write(receipt, descendant.to_string()).unwrap();
    unsafe {
        libc::_exit(0);
    }
}

pub fn descendant_pipe_regression() {
    let temporary = tempdir();
    let receipt = temporary.path().join("descendant.pid");
    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .args([
            "--exact",
            "native_inherited_pipe_probe",
            "--ignored",
            "--nocapture",
        ])
        .env_clear()
        .env("COVEN_PIPE_PID_FILE", &receipt)
        .env("TMPDIR", temporary.path())
        .current_dir(temporary.path());
    let mut running = Running::spawn(command);
    let ready_deadline = Instant::now() + Duration::from_secs(3);
    while running.alive() {
        assert!(
            Instant::now() < ready_deadline,
            "inert pipe-holder leader did not exit"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(
        running
            .child
            .as_mut()
            .unwrap()
            .try_wait()
            .unwrap()
            .unwrap()
            .success()
    );
    let descendant: libc::pid_t = fs::read_to_string(receipt).unwrap().parse().unwrap();
    // Explicitly reap the leader before finish, reproducing the ownership gap.
    running.deadline = Instant::now() + Duration::from_millis(150);
    let started = Instant::now();
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| running.finish()));
    let panic = result.expect_err("inherited pipes did not reach their command deadline");
    let message = panic
        .downcast_ref::<String>()
        .map(String::as_str)
        .or_else(|| panic.downcast_ref::<&str>().copied())
        .unwrap_or("");
    assert!(
        message.contains("native CLI pipe completion timeout"),
        "unexpected failure: {message}"
    );
    assert!(
        started.elapsed() >= Duration::from_millis(100),
        "pipe wait did not exercise its deadline"
    );
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "pipe cleanup exceeded its bounded drain"
    );
    #[cfg(target_os = "linux")]
    {
        let deadline = Instant::now() + Duration::from_secs(1);
        loop {
            match fs::read_to_string(format!("/proc/{descendant}/stat")) {
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => break,
                Ok(stat)
                    if stat
                        .rsplit_once(')')
                        .unwrap()
                        .1
                        .trim_start()
                        .starts_with('Z') =>
                {
                    break;
                }
                result => {
                    assert!(
                        Instant::now() < deadline,
                        "owned pipe-holder still running: {result:?}"
                    );
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
        }
    }
    #[cfg(not(target_os = "linux"))]
    let _ = descendant;
}

pub fn command(
    args: &[String],
    cwd: &Path,
    env: &BTreeMap<String, String>,
    mask: u32,
    limited: bool,
) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_coven"));
    command
        .args(args)
        .current_dir(cwd)
        .env_clear()
        .envs(env)
        .env("PATH", "")
        .env("LANG", "C.UTF-8")
        .env("LC_ALL", "C.UTF-8")
        .env("TMPDIR", cwd);
    unsafe {
        command.pre_exec(move || {
            libc::umask(mask as libc::mode_t);
            if limited {
                libc::signal(libc::SIGXFSZ, libc::SIG_IGN);
                let mut limits = std::mem::MaybeUninit::<libc::rlimit>::uninit();
                if libc::getrlimit(libc::RLIMIT_FSIZE, limits.as_mut_ptr()) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                let mut limits = limits.assume_init();
                limits.rlim_cur = 128;
                if libc::setrlimit(libc::RLIMIT_FSIZE, &limits) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
            }
            Ok(())
        });
    }
    command
}
pub fn cli(
    args: &[String],
    cwd: &Path,
    env: &BTreeMap<String, String>,
    mask: u32,
    limited: bool,
) -> Output {
    Running::spawn(command(args, cwd, env, mask, limited)).finish()
}
pub fn environment(root: &Path) -> BTreeMap<String, String> {
    fs::create_dir_all(root.join("home")).unwrap();
    let mut env = BTreeMap::from([
        ("HOME".into(), root.join("home").to_str().unwrap().into()),
        ("COVEN_COMMAND".into(), "coven".into()),
        ("COVEN_MULTIPLEXER".into(), "".into()),
    ]);
    for (key, suffix) in [
        ("XDG_CONFIG_HOME", "config"),
        ("XDG_DATA_HOME", "data"),
        ("XDG_STATE_HOME", "state"),
        ("XDG_CACHE_HOME", "cache"),
        ("XDG_RUNTIME_DIR", "runtime"),
    ] {
        env.insert(
            key.into(),
            root.join("home").join(suffix).to_str().unwrap().into(),
        );
    }
    env
}
fn uuid(value: &str) {
    let hex = value.replace('-', "");
    assert_eq!(hex.len(), 32);
    assert!(
        hex.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    );
    assert_eq!(&hex[12..13], "4");
    assert!(matches!(&hex[16..17], "8" | "9" | "a" | "b"));
    if value.len() == 36 {
        assert_eq!(
            value,
            format!(
                "{}-{}-{}-{}-{}",
                &hex[..8],
                &hex[8..12],
                &hex[12..16],
                &hex[16..20],
                &hex[20..]
            )
        );
    } else {
        assert_eq!(value.len(), 32);
    }
}
fn clock(value: &str) {
    assert!(valid_clock(value), "invalid/stale/future clock {value}");
}
fn valid_clock(value: &str) -> bool {
    if !value.is_ascii() || !value.ends_with("+00:00") || !(value.len() == 25 || value.len() == 32)
    {
        return false;
    }
    let bytes = value.as_bytes();
    for at in [4, 7] {
        if bytes[at] != b'-' {
            return false;
        }
    }
    if bytes[10] != b'T' {
        return false;
    }
    for at in [13, 16] {
        if bytes[at] != b':' {
            return false;
        }
    }
    if value.len() == 32 {
        if bytes[19] != b'.' || !bytes[20..26].iter().all(u8::is_ascii_digit) {
            return false;
        }
    }
    let number = |a, b| value[a..b].parse::<i32>().unwrap_or(-1);
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    tm.tm_year = number(0, 4) - 1900;
    tm.tm_mon = number(5, 7) - 1;
    tm.tm_mday = number(8, 10);
    tm.tm_hour = number(11, 13);
    tm.tm_min = number(14, 16);
    tm.tm_sec = number(17, 19);
    if !((0..12).contains(&tm.tm_mon)
        && (1..=31).contains(&tm.tm_mday)
        && (0..24).contains(&tm.tm_hour)
        && (0..60).contains(&tm.tm_min)
        && (0..60).contains(&tm.tm_sec))
    {
        return false;
    }
    let original = (
        tm.tm_year, tm.tm_mon, tm.tm_mday, tm.tm_hour, tm.tm_min, tm.tm_sec,
    );
    let seconds = unsafe { libc::timegm(&mut tm) };
    if (
        tm.tm_year, tm.tm_mon, tm.tm_mday, tm.tm_hour, tm.tm_min, tm.tm_sec,
    ) != original
    {
        return false;
    }
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    (seconds as i64 - now).abs() < 120
}
fn metadata(
    a: &Value,
    b: &Value,
    kind: &str,
    inputs: &[Vec<u8>],
    bindings: &mut BTreeMap<String, String>,
) {
    let a = a.as_str().expect("captured metadata string");
    let b = b.as_str().expect("actual metadata string");
    if inputs
        .iter()
        .any(|raw| raw.windows(a.len()).any(|part| part == a.as_bytes()))
    {
        assert_eq!(a, b, "frozen metadata changed");
        return;
    }
    if kind == "uuid" {
        uuid(b);
    } else {
        clock(b);
    }
    if let Some(old) = bindings.insert(a.into(), b.into()) {
        assert_eq!(old, b, "metadata binding inconsistent");
    }
}
fn result_bindings(
    a: &Value,
    b: &Value,
    inputs: &[Vec<u8>],
    bindings: &mut BTreeMap<String, String>,
) {
    for key in ["workspace_id", "epoch_id", "mutation_id"] {
        if a.get(key).is_some_and(Value::is_string) {
            metadata(&a[key], &b[key], "uuid", inputs, bindings);
        }
    }
    if let Some(task) = a.get("task") {
        for key in ["created_at", "updated_at"] {
            if task.get(key).is_some_and(Value::is_string) {
                metadata(&task[key], &b["task"][key], "clock", inputs, bindings);
            }
        }
    }
    if let Some(result) = a.get("result") {
        result_bindings(result, &b["result"], inputs, bindings);
    }
    for (old, new, prefix) in [
        (
            &a["preserved_artifacts"],
            &b["preserved_artifacts"],
            "task-ledger-aborted-",
        ),
        (
            &a["recovery"]["backup_path"],
            &b["recovery"]["backup_path"],
            "",
        ),
    ] {
        if let Some(old) = old.as_str() {
            let new = new.as_str().unwrap();
            assert_eq!(Path::new(old).parent(), Path::new(new).parent());
            let old = Path::new(old)
                .file_name()
                .unwrap()
                .to_str()
                .unwrap()
                .strip_prefix(prefix)
                .unwrap();
            let new = Path::new(new)
                .file_name()
                .unwrap()
                .to_str()
                .unwrap()
                .strip_prefix(prefix)
                .unwrap();
            metadata(
                &Value::String(old.into()),
                &Value::String(new.into()),
                "uuid",
                inputs,
                bindings,
            );
        }
    }
}
fn semantic(pattern: &str, text: &str) {
    let text = text.to_ascii_lowercase();
    assert!(
        pattern.split('|').any(|word| {
            text.as_bytes().windows(word.len()).any(|candidate| {
                candidate
                    .iter()
                    .zip(word.as_bytes())
                    .all(|(actual, expected)| *expected == b'.' || actual == expected)
            })
        }),
        "semantic {pattern}: {text}"
    );
}
fn ascii_json(text: &str) -> String {
    let quoted = serde_json::to_string(text).unwrap();
    let mut output = String::new();
    for c in quoted.chars() {
        if c.is_ascii() && c != '\x7f' {
            output.push(c);
        } else {
            let mut units = [0; 2];
            for unit in c.encode_utf16(&mut units) {
                output.push_str(&format!("\\u{unit:04x}"));
            }
        }
    }
    output[1..output.len() - 1].into()
}
pub fn rebind_path(raw: &[u8], old: &Path, new: &Path) -> Vec<u8> {
    let old = old.to_str().unwrap();
    let new = new.to_str().unwrap();
    let raw = replace(raw, ascii_json(old).as_bytes(), ascii_json(new).as_bytes());
    let raw = replace(
        &raw,
        serde_json::to_string(old)
            .unwrap()
            .trim_matches('"')
            .as_bytes(),
        serde_json::to_string(new)
            .unwrap()
            .trim_matches('"')
            .as_bytes(),
    );
    replace(&raw, old.as_bytes(), new.as_bytes())
}
pub fn seed_bytes(corpus: &Corpus, entry: &Entry, root: &Path, w: &Path) -> Vec<u8> {
    let original = PathBuf::from(bound(&corpus.rows[0].scope, root)).join("workspace");
    rebind_path(&corpus.bytes(entry, root), &original, w)
}
pub fn validate_created(corpus: &Corpus, root: &Path, w: &Path, live: bool) {
    let actual = snapshot(w);
    let entries = corpus
        .entries(&corpus.rows[0].output)
        .iter()
        .filter_map(|e| e.path.strip_prefix("workspace/").map(|name| (name, e)))
        .collect::<BTreeMap<_, _>>();
    assert_eq!(
        actual.keys().map(String::as_str).collect::<Vec<_>>(),
        entries.keys().copied().collect::<Vec<_>>()
    );
    let mut bindings = BTreeMap::new();
    if live {
        for name in ["coven.json", "state/tasks.json", "logs/events.jsonl"] {
            let old = seed_bytes(corpus, entries[name], root, w);
            if name == "coven.json" {
                let a: Value = serde_json::from_slice(&old).unwrap();
                let b: Value = serde_json::from_slice(&actual[name].bytes).unwrap();
                metadata(
                    &a["created_at"],
                    &b["created_at"],
                    "clock",
                    &[],
                    &mut bindings,
                );
            } else if name == "state/tasks.json" {
                let a: Value = serde_json::from_slice(&old).unwrap();
                let b: Value = serde_json::from_slice(&actual[name].bytes).unwrap();
                assert_eq!(a.as_array().unwrap().len(), b.as_array().unwrap().len());
                for (a, b) in a.as_array().unwrap().iter().zip(b.as_array().unwrap()) {
                    for key in ["created_at", "updated_at"] {
                        metadata(&a[key], &b[key], "clock", &[], &mut bindings);
                    }
                }
            } else {
                let a = old
                    .split(|b| *b == b'\n')
                    .filter(|v| !v.is_empty())
                    .collect::<Vec<_>>();
                let b = actual[name]
                    .bytes
                    .split(|b| *b == b'\n')
                    .filter(|v| !v.is_empty())
                    .collect::<Vec<_>>();
                assert_eq!(a.len(), b.len());
                let mut identities = BTreeSet::new();
                for (a, b) in a.into_iter().zip(b) {
                    let a: Value = serde_json::from_slice(a).unwrap();
                    let b: Value = serde_json::from_slice(b).unwrap();
                    assert!(identities.insert(b["event_id"].as_str().unwrap().to_owned()));
                    metadata(&a["event_id"], &b["event_id"], "uuid", &[], &mut bindings);
                    metadata(&a["ts"], &b["ts"], "clock", &[], &mut bindings);
                }
            }
        }
    }
    for (name, entry) in entries {
        let observed = &actual[name];
        assert_eq!(
            (&*observed.kind, observed.mode),
            (entry.kind.as_str(), entry.mode)
        );
        if entry.kind == "file" {
            let expected = substitute(&seed_bytes(corpus, entry, root, w), &bindings);
            assert_eq!(
                observed.bytes, expected,
                "bootstrap whole-template bytes {name}"
            );
            assert_eq!(observed.nlink, 1);
            if live {
                let now = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap()
                    .as_secs() as i64;
                assert!((observed.mtime.0 - now).abs() < 120);
            }
        }
    }
}
fn terminal_paths(raw: &[u8]) -> Vec<u8> {
    let text = String::from_utf8(raw.to_vec()).unwrap();
    // The init CLI data-escapes the root in both INFO messages that contain it.
    let prefix = "[INFO] Coven workspace: ";
    if let Some(rest) = text.strip_prefix(prefix) {
        // Root may itself contain a newline. The following INFO marker is the
        // boundary, not the first newline in user data.
        let end = rest.find("\n[INFO]").unwrap_or_else(|| rest.len() - 1);
        text.replace(&rest[..end], &ascii_json(&rest[..end]))
            .into_bytes()
    } else {
        raw.to_vec()
    }
}

pub fn normalization_checks() {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs() as libc::time_t;
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    assert!(!unsafe { libc::gmtime_r(&now, &mut tm) }.is_null());
    let stamp = format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}+00:00",
        tm.tm_year + 1900,
        tm.tm_mon + 1,
        tm.tm_mday,
        tm.tm_hour,
        tm.tm_min,
        tm.tm_sec
    );
    clock(&stamp);
    let identity = "12345678-1234-4234-8234-123456789abc";
    uuid(identity);
    let original = format!(
        "{{\"created_at\":\"{stamp}\",\"name\":\"{stamp}\",\"literal_id\":\"{identity}\"}}"
    );
    let normalized = slots(
        original.as_bytes(),
        &["created_at"],
        &stamp,
        "2000-01-01T00:00:00+00:00",
    );
    let value: Value = serde_json::from_slice(&normalized).unwrap();
    assert_eq!(value["created_at"], "2000-01-01T00:00:00+00:00");
    assert_eq!(value["name"], stamp);
    assert_eq!(value["literal_id"], identity);
    for name in [
        "goal.md",
        "dashboard.md",
        "coven.toml",
        "prompts/solo.md",
        "unrelated.bin",
    ] {
        let fields: &[&str] = if name == "coven.json" {
            &["created_at"]
        } else {
            &[]
        };
        assert_eq!(
            slots(
                original.as_bytes(),
                fields,
                &stamp,
                "2000-01-01T00:00:00+00:00"
            ),
            original.as_bytes()
        );
    }
    let event = format!(
        "{{\"event_id\":\"{identity}\",\"ts\":\"{stamp}\",\"type\":\"workspace.created\",\"name\":\"{stamp} {identity}\"}}\n"
    );
    let event = slots(
        event.as_bytes(),
        &["event_id"],
        identity,
        "00000000-0000-4000-8000-000000000000",
    );
    let event = slots(&event, &["ts"], &stamp, "2000-01-01T00:00:00+00:00");
    let value: Value = serde_json::from_slice(&event).unwrap();
    assert_eq!(value["name"], format!("{stamp} {identity}"));
    assert_eq!(value["event_id"], "00000000-0000-4000-8000-000000000000");
    assert_eq!(value["ts"], "2000-01-01T00:00:00+00:00");
    for invalid in [
        format!("{stamp}tail"),
        "2001-02-03T04:05:06+00:00".into(),
        stamp.replace("+00:00", "Z"),
        "bad".into(),
    ] {
        assert!(!valid_clock(&invalid), "invalid clock accepted");
    }
    for invalid in [Value::from(123), Value::Null] {
        assert!(invalid.as_str().is_none());
    }
}
fn quote(text: &str) -> String {
    if !text.is_empty()
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_@%+=:,./-".contains(&b))
    {
        text.into()
    } else {
        format!("'{}'", text.replace('\'', "'\"'\"'"))
    }
}
pub fn safe_manifest(raw: &[u8], actual_path: &Path, env: &BTreeMap<String, String>) -> Vec<u8> {
    let expected = String::from_utf8(raw.to_vec()).unwrap();
    let value: toml::Value = toml::from_str(&expected).unwrap();
    let mut golden = expected.clone();
    let root = actual_path.parent().unwrap().parent().unwrap();
    if !root
        .to_str()
        .unwrap()
        .chars()
        .any(|c| matches!(c, '\'' | '%' | '\\'))
    {
        return raw.to_vec();
    }
    let mut count = 0;
    for window in value["sessions"][0]["windows"].as_array().unwrap() {
        let Some(agent) = window["name"].as_str().unwrap().strip_prefix("agent-") else {
            continue;
        };
        let old = window["panes"][0]["command"].as_str().unwrap();
        let old_prefix = format!(
            "printf 'Agent: {agent}\\nPrompt: {}/prompts/{agent}.md\\n'",
            root.display()
        );
        let tail = old.strip_prefix(&old_prefix).unwrap();
        assert!(tail.starts_with("; "));
        let prefix = format!(
            "printf '%s\\n' {} {}",
            quote(&format!("Agent: {agent}")),
            quote(&format!("Prompt: {}/prompts/{agent}.md", root.display()))
        );
        let new = format!("{prefix}{tail}");
        let mut checker = Command::new("/bin/sh");
        checker
            .args(["-n", "-c", &new])
            .current_dir(root)
            .env_clear()
            .envs(env)
            .env("PATH", "");
        let syntax = Running::spawn(checker).finish();
        assert!(syntax.status.success() && syntax.stdout.is_empty() && syntax.stderr.is_empty());
        // Coven's TOML strings use JSON-compatible ASCII escaping. Replace only
        // this exact line, preserving every other template byte and command tail.
        let line = format!(
            "command = {}",
            serde_json::to_string(old)
                .unwrap()
                .replace('\x7f', "\\u007f")
        );
        let replacement = format!(
            "command = {}",
            serde_json::to_string(&new)
                .unwrap()
                .replace('\x7f', "\\u007f")
        );
        assert_eq!(golden.matches(&line).count(), 1);
        golden = golden.replacen(&line, &replacement, 1);
        count += 1;
    }
    assert!(count > 0);
    golden.into_bytes()
}
