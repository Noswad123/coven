//! All original task-writer cases, historical protocol bytes and live native peers.
use crate::{
    task_writer_io as io,
    task_writer_json::{self as json, Kind, Node},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::Deserialize;
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::{CString, OsString},
    fs::{self, File, OpenOptions},
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::{
            ffi::OsStrExt,
            ffi::OsStringExt,
            fs::{OpenOptionsExt, PermissionsExt, symlink},
        },
    },
    path::{Component, Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

const RAW: &[u8] = include_bytes!("../retirement/fixtures/integration_tasks_writers.json");
const PROOF: &[u8] =
    include_bytes!("../retirement/fixtures/integration_tasks_writers_provenance.json");
const PROOF_SHA: &str = "2bff7906b2485b9b0b262c9f20af101fd8e96031c9580bea547a3958065eceb4";
const TOKEN: &str = "__INTEGRATION_WORKSPACE_RUN__";
const PIN: &str = "a6ab8bfa27a069e21bb6126c1a40f453b5dae252";

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    path: String,
    kind: String,
    mode: u32,
    links: u64,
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
struct View {
    workspace_id: String,
    epoch_id: String,
    sequence: u64,
    revision: String,
    tasks: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Metadata {
    old: String,
    kind: String,
    source: String,
    task_id: Option<String>,
    field: String,
    index: Option<usize>,
    path: Option<String>,
}
#[derive(Deserialize)]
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
    scope: String,
    argv: Vec<String>,
    cwd: String,
    home: String,
    input: String,
    output: String,
    before_view: Option<View>,
    after_view: Option<View>,
    metadata: Vec<Metadata>,
    code: i32,
    stdout: String,
    stderr: String,
    transition: BTreeMap<String, Transition>,
    semantic: Option<String>,
    parser: bool,
    lock_allowed: bool,
    safe_human: bool,
    backend: Option<String>,
    action: Option<String>,
    closed_stdout: Option<bool>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Case {
    id: String,
    category: String,
    label: String,
    operations: Vec<String>,
    auxiliary: Option<Value>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Guard {
    id: String,
    category: String,
    operations: Vec<String>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Source {
    schema: u32,
    pin: String,
    cases: Vec<Case>,
    counts: BTreeMap<String, usize>,
    rows: Vec<Envelope>,
    guards: Vec<Guard>,
    trees: BTreeMap<String, String>,
    blobs: BTreeMap<String, Blob>,
    original_assertions: Vec<Value>,
}
struct Corpus {
    cases: Vec<Case>,
    rows: BTreeMap<String, Row>,
    guards: Vec<Guard>,
    trees: BTreeMap<String, Vec<Entry>>,
    blobs: BTreeMap<String, Vec<u8>>,
    counts: BTreeMap<String, usize>,
}

impl Corpus {
    fn load() -> Self {
        assert_eq!(io::sha(PROOF), PROOF_SHA);
        let proof: Value = serde_json::from_slice(PROOF).unwrap();
        assert_eq!(proof["pin"], PIN);
        assert_eq!(proof["corpus_sha256"].as_str().unwrap(), io::sha(RAW));
        assert_eq!(
            proof["source_sha256"]
                .as_object()
                .unwrap()
                .keys()
                .filter(|p| p.starts_with("runner/") && p.ends_with(".py"))
                .count(),
            25
        );
        let source: Source = serde_json::from_slice(RAW).unwrap();
        assert_eq!((source.schema, source.pin.as_str()), (1, PIN));
        assert_eq!(source.cases.len(), 262);
        assert_eq!(source.rows.len(), 667);
        assert_eq!(proof["reference_operation_count"], 667);
        assert_eq!(
            serde_json::to_value(source.rows.iter().map(|row| &row.id).collect::<Vec<_>>())
                .unwrap(),
            proof["reference_operation_manifest"]
        );
        let expected: BTreeMap<String, usize> = serde_json::from_str(r#"{"CAS":12,"add":60,"assign":32,"authority-admission":14,"dashboard-checkpoint":1,"end-to-end":2,"human":4,"human-policy":1,"invalid-title":12,"missing-logs-parent":4,"mixed-direction":4,"mixed-race":6,"native-argument-profile":1,"native-source-profile":2,"parser":34,"prepare-lock":2,"prepared":6,"queued-import":2,"repeated-flags":2,"replay":9,"runtime-control":8,"secondary":16,"snapshot-preflight":18,"source-bytes":8,"workspace":2}"#).unwrap();
        assert_eq!(source.counts, expected);
        assert!(!source.original_assertions.is_empty());
        let mut counts = BTreeMap::new();
        let mut ids = BTreeSet::new();
        let mut operation_ids = BTreeSet::new();
        let manifest = proof["scenario_manifest"].as_array().unwrap();
        assert_eq!(manifest.len(), source.cases.len());
        for (case, reference) in source.cases.iter().zip(manifest) {
            assert_eq!(reference["id"], case.id);
            assert_eq!(reference["label"], case.label);
            assert_eq!(reference["category"], case.category);
            assert_eq!(
                reference["operations"],
                serde_json::to_value(&case.operations).unwrap()
            );
            assert_eq!(reference.get("auxiliary"), case.auxiliary.as_ref());
            assert!(ids.insert(case.id.clone()));
            *counts.entry(case.category.clone()).or_insert(0usize) += 1;
            for id in &case.operations {
                assert!(operation_ids.insert(id.clone()));
            }
            if let Some(auxiliary) = &case.auxiliary {
                if let Some(variants) = auxiliary.get("variants") {
                    for variant in variants.as_array().unwrap() {
                        for id in variant["operations"].as_array().unwrap() {
                            assert!(operation_ids.insert(id.as_str().unwrap().to_owned()));
                        }
                    }
                }
            }
        }
        assert_eq!(counts, expected);
        assert_eq!(source.guards.len(), 2);
        for guard in &source.guards {
            assert!(guard.id.starts_with("uncounted-closed-stdout/"));
            assert_eq!(guard.category, "closed-stdout");
            for id in &guard.operations {
                assert!(operation_ids.insert(id.clone()));
            }
        }
        let mut rows = BTreeMap::new();
        for envelope in source.rows {
            assert_eq!(io::sha(envelope.json.as_bytes()), envelope.sha256);
            let row: Row = serde_json::from_str(&envelope.json).unwrap();
            assert!(
                [
                    "candidate",
                    "historical-peer-now-native",
                    "linearization",
                    "linearization-list"
                ]
                .contains(&row.scope.as_str())
            );
            if let Some(backend) = &row.backend {
                assert!(["snapshot", "ledger"].contains(&backend.as_str()));
            }
            if let Some(action) = &row.action {
                assert!(["add", "assign"].contains(&action.as_str()));
            }
            assert_eq!(row.id, envelope.id);
            assert!(operation_ids.contains(&row.id));
            assert!(rows.insert(row.id.clone(), row).is_none());
        }
        assert_eq!(rows.keys().cloned().collect::<BTreeSet<_>>(), operation_ids);
        let blobs: BTreeMap<_, _> = source
            .blobs
            .into_iter()
            .map(|(key, blob)| {
                assert!(blob.length < 40 * 1024 * 1024);
                let mut raw = Vec::with_capacity(blob.length);
                for (encoded, count) in blob.chunks {
                    let part = STANDARD.decode(encoded).unwrap();
                    assert!(!part.is_empty() && part.len() <= 4096 && count > 0);
                    assert!(raw.len() + part.len() * count <= blob.length);
                    for _ in 0..count {
                        raw.extend_from_slice(&part);
                    }
                }
                assert_eq!(raw.len(), blob.length);
                assert_eq!(io::sha(&raw), key);
                (key, raw)
            })
            .collect();
        let trees: BTreeMap<_, _> = source
            .trees
            .into_iter()
            .map(|(key, raw)| {
                assert_eq!(io::sha(raw.as_bytes()), key);
                let entries: Vec<Entry> = serde_json::from_str(&raw).unwrap();
                let mut names = BTreeSet::new();
                for entry in &entries {
                    assert!(
                        Path::new(&entry.path)
                            .components()
                            .all(|p| matches!(p, Component::Normal(_)))
                    );
                    assert!(names.insert(entry.path.clone()));
                    if let Some(blob) = &entry.blob {
                        assert!(blobs.contains_key(blob));
                    }
                }
                (key, entries)
            })
            .collect();
        for row in rows.values() {
            assert!(trees.contains_key(&row.input) && trees.contains_key(&row.output));
            assert!(blobs.contains_key(&row.stdout) && blobs.contains_key(&row.stderr));
        }
        Self {
            cases: source.cases,
            rows,
            guards: source.guards,
            trees,
            blobs,
            counts,
        }
    }
    fn bind(&self, text: &str, run: &Path) -> String {
        text.replace(TOKEN, run.to_str().unwrap())
    }
    fn bytes(&self, key: &str, run: &Path) -> Vec<u8> {
        io::replace(
            &self.blobs[key],
            TOKEN.as_bytes(),
            run.as_os_str().as_bytes(),
        )
    }
}

#[derive(Clone)]
struct Expected {
    kind: String,
    mode: u32,
    links: u64,
    data: Vec<u8>,
}
type Tree = BTreeMap<String, Expected>;
struct Graph<'a> {
    corpus: &'a Corpus,
    run: &'a Path,
    root: PathBuf,
    bindings: BTreeMap<String, String>,
}
impl<'a> Graph<'a> {
    fn new(corpus: &'a Corpus, run: &'a Path, cwd: &str) -> Self {
        let root = PathBuf::from(corpus.bind(cwd, run));
        assert!(root.starts_with(run));
        assert!(
            root.strip_prefix(run)
                .unwrap()
                .components()
                .all(|c| matches!(c, Component::Normal(_)))
        );
        Self {
            corpus,
            run,
            root,
            bindings: BTreeMap::new(),
        }
    }
    fn transform(&self, raw: &[u8]) -> Vec<u8> {
        if !self
            .bindings
            .iter()
            .any(|(old, new)| old != new && raw.windows(old.len()).any(|s| s == old.as_bytes()))
        {
            return raw.to_vec();
        }
        json::substitute(raw, &self.bindings)
    }
    fn view(&mut self, view: &View) {
        let raw = self.corpus.bytes(&view.tasks, self.run);
        assert_eq!(
            io::sha(&raw),
            view.tasks,
            "canonical reference tasks, no root slots"
        );
        let bound = self.transform(&raw);
        let expected = format!(
            "tasks-ledger:v1:{}:{}:{}:{}",
            view.workspace_id,
            view.epoch_id,
            view.sequence,
            io::sha(&bound)
        );
        assert_eq!(
            view.revision,
            format!(
                "tasks-ledger:v1:{}:{}:{}:{}",
                view.workspace_id,
                view.epoch_id,
                view.sequence,
                io::sha(&raw)
            )
        );
        self.bindings.insert(view.revision.clone(), expected);
    }
    fn revisions(&mut self, row: &Row) {
        for view in [&row.before_view, &row.after_view].into_iter().flatten() {
            self.view(view);
        }
        for key in [&row.input, &row.output] {
            if let Some(entry) = self.corpus.trees[key]
                .iter()
                .find(|e| e.path == "state/tasks.json" && e.kind == "file")
            {
                let raw = self.corpus.bytes(entry.blob.as_ref().unwrap(), self.run);
                let bound = self.transform(&raw);
                self.bindings.insert(
                    format!("tasks-sha256:{}", io::sha(&raw)),
                    format!("tasks-sha256:{}", io::sha(&bound)),
                );
            }
        }
    }
    fn tree(&mut self, key: &str) -> Tree {
        let entries = self.corpus.trees[key].clone();
        // Frames are sorted by sequence. Each expected previous_digest is
        // recomputed from captured bytes, never taken from an observed digest.
        let mut frames = BTreeMap::new();
        for entry in entries.iter().filter(|e| {
            e.path.starts_with("state/task-ledger/")
                && e.path.ends_with(".frame")
                && e.kind == "file"
        }) {
            let raw = self.corpus.bytes(entry.blob.as_ref().unwrap(), self.run);
            if !raw.starts_with(b"{") {
                continue;
            } // original corrupt-frame refusal
            let original = Node::parse(&raw);
            let payload = original.get("payload");
            assert_eq!(
                original.get("length").integer() as usize,
                payload.end - payload.start
            );
            assert_eq!(
                original.get("sha256").text(),
                io::sha(&raw[payload.start..payload.end])
            );
            let bound = self.transform(&raw);
            let parsed = Node::parse(&bound);
            let payload = parsed.get("payload");
            let digest = io::sha(&bound[payload.start..payload.end]);
            let final_bytes = json::edits(
                &bound,
                vec![
                    (
                        parsed.get("length").start,
                        parsed.get("length").end,
                        (payload.end - payload.start).to_string().into_bytes(),
                    ),
                    (
                        parsed.get("sha256").start,
                        parsed.get("sha256").end,
                        serde_json::to_vec(&digest).unwrap(),
                    ),
                ],
            );
            self.bindings.insert(io::sha(&raw), io::sha(&final_bytes));
            frames.insert(entry.path.clone(), final_bytes);
        }
        let mut result = Tree::new();
        for entry in entries {
            let mut data = match entry.kind.as_str() {
                "file" => self.corpus.bytes(entry.blob.as_ref().unwrap(), self.run),
                "link" => self
                    .corpus
                    .bind(entry.target.as_ref().unwrap(), self.run)
                    .into_bytes(),
                "dir" => Vec::new(),
                _ => panic!("unsupported task fixture node"),
            };
            if let Some(frame) = frames.remove(&entry.path) {
                data = frame;
            } else if entry.kind == "file" && entry.path.ends_with(".jsonl") {
                let mut output = Vec::new();
                for line in data.split_inclusive(|b| *b == b'\n') {
                    // Invalid observational input is opaque and may only be
                    // preserved/refused; no metadata binding is permitted in it.
                    if line.starts_with(b"{") {
                        output.extend(self.transform(line));
                    } else {
                        output.extend_from_slice(line);
                    }
                }
                data = output;
            } else if entry.kind == "file" && entry.path.ends_with(".json") {
                data = self.transform(&data);
            }
            if entry.path == "state/runtime-launch-control.json" && data.starts_with(b"{") {
                let parsed = Node::parse(&data);
                if let Some(location) = parsed.optional("location") {
                    use std::os::unix::fs::MetadataExt;
                    assert_eq!(location.get("root").text(), self.root.to_str().unwrap());
                    assert_eq!(location.get("device").integer(), 1);
                    let relative = self.root.strip_prefix(self.run).unwrap().to_str().unwrap();
                    let expected_inode =
                        u64::from_str_radix(&io::sha(relative.as_bytes())[..12], 16).unwrap();
                    assert_eq!(
                        location.get("inode").integer(),
                        expected_inode,
                        "guard the historical OS metadata provider slot"
                    );
                    let meta = fs::metadata(&self.root).unwrap();
                    let changes = [("device", meta.dev()), ("inode", meta.ino())]
                        .into_iter()
                        .map(|(name, value)| {
                            let node = location.get(name);
                            (node.start, node.end, value.to_string().into_bytes())
                        })
                        .collect();
                    data = json::edits(&data, changes);
                }
            }
            result.insert(
                entry.path,
                Expected {
                    kind: entry.kind,
                    mode: entry.mode,
                    links: entry.links,
                    data,
                },
            );
        }
        result
    }
    fn args(&self, argv: &[String]) -> Vec<String> {
        argv.iter()
            .enumerate()
            .map(|(i, arg)| {
                let arg = self.corpus.bind(arg, self.run);
                if i > 0 && argv[i - 1] == "--expect-revision" {
                    self.bindings.get(&arg).cloned().unwrap_or(arg)
                } else {
                    arg
                }
            })
            .collect()
    }
    fn command(&self, binary: &Path, row: &Row) -> Command {
        let mut command = io::command(binary, self.run, &self.root);
        command
            .env("HOME", self.corpus.bind(&row.home, self.run))
            .args(self.args(&row.argv));
        command
    }
    fn install(&mut self, key: &str) {
        fs::create_dir_all(&self.root).unwrap();
        let tree = self.tree(key);
        for (path, entry) in &tree {
            create(&self.root, path, entry);
        }
        for (path, entry) in tree.iter().rev() {
            let name = CString::new(self.root.join(path).as_os_str().as_bytes()).unwrap();
            let times = [libc::timespec {
                tv_sec: 1,
                tv_nsec: 0,
            }; 2];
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
            if entry.kind != "link" {
                fs::set_permissions(self.root.join(path), fs::Permissions::from_mode(entry.mode))
                    .unwrap();
            }
        }
        check_tree(&io::files(&self.root), &tree, false);
    }
    fn delta(&mut self, previous: &str, next: &str) {
        let before = self.tree(previous);
        let after = self.tree(next);
        check_tree(&io::files(&self.root), &before, false);
        for (path, entry) in before
            .iter()
            .rev()
            .filter(|(path, _)| !after.contains_key(*path))
        {
            if entry.kind == "dir" {
                fs::remove_dir(self.root.join(path)).unwrap();
            } else {
                fs::remove_file(self.root.join(path)).unwrap();
            }
        }
        for (path, entry) in &after {
            if let Some(old) = before.get(path) {
                assert_eq!(old.kind, entry.kind);
                if old.data != entry.data {
                    assert_eq!(entry.kind, "file");
                    fs::write(self.root.join(path), &entry.data).unwrap();
                }
                if old.mode != entry.mode && entry.kind != "link" {
                    fs::set_permissions(
                        self.root.join(path),
                        fs::Permissions::from_mode(entry.mode),
                    )
                    .unwrap();
                }
            } else {
                create(&self.root, path, entry);
            }
        }
        check_tree(&io::files(&self.root), &after, false);
    }
    fn metadata(&mut self, row: &Row, actual: &BTreeMap<String, io::Fact>) {
        for slot in &row.metadata {
            let value = match slot.source.as_str() {
                "task" => {
                    let tasks = Node::parse(&actual["state/tasks.json"].data);
                    tasks
                        .items()
                        .iter()
                        .find(|t| t.get("id").text() == slot.task_id.as_deref().unwrap())
                        .unwrap()
                        .get(&slot.field)
                        .text()
                        .to_owned()
                }
                "event" => {
                    let raw = actual["logs/events.jsonl"]
                        .data
                        .split(|b| *b == b'\n')
                        .nth(slot.index.unwrap())
                        .unwrap();
                    Node::parse(raw).get(&slot.field).text().to_owned()
                }
                "frame" => Node::parse(&actual[slot.path.as_ref().unwrap()].data)
                    .get("payload")
                    .get("result")
                    .get(&slot.field)
                    .text()
                    .to_owned(),
                _ => panic!("unsupported original metadata slot"),
            };
            validate_metadata(&value, &slot.kind);
            if let Some(old) = self.bindings.insert(slot.old.clone(), value.clone()) {
                assert_eq!(old, value, "frozen identity/clock changed");
            }
        }
        self.revisions(row);
    }
    fn result(&self, row: &Row, actual: &io::Streams) {
        let closed = row.closed_stdout.unwrap_or(false);
        assert_eq!(
            actual.code,
            if closed { 1 } else { row.code },
            "{} exit: {:?}",
            row.id,
            actual.err
        );
        if closed {
            assert!(actual.out.is_empty() && actual.err.len() <= 4096);
            return;
        }
        let reference = self.corpus.bytes(&row.stdout, self.run);
        if row.code != 0 {
            assert!(actual.out.is_empty() && reference.is_empty() && !actual.err.is_empty());
            if let Some(pattern) = &row.semantic {
                assert!(
                    json::semantic(pattern, std::str::from_utf8(&actual.err).unwrap()),
                    "{} semantic {}: {:?}",
                    row.id,
                    pattern,
                    actual.err
                );
            }
            assert_eq!(row.code, if row.parser { 2 } else { 1 });
            return;
        }
        let secondary = row.scenario.starts_with("secondary/");
        if reference.starts_with(b"{") || reference.starts_with(b"[") {
            let expected = Node::parse(&self.transform(&reference));
            let actual_node = Node::parse(&actual.out);
            assert!(actual.out.ends_with(b"\n") && !actual.out.ends_with(b"\n\n"));
            assert!(actual.err.is_empty(), "JSON stderr leak: {}", row.id);
            if secondary {
                let warnings = |node: &Node| -> Vec<String> {
                    node.optional("delivery")
                        .unwrap_or(node)
                        .get("warnings")
                        .items()
                        .iter()
                        .map(|v| v.text().to_owned())
                        .collect()
                };
                let expected_warnings = warnings(&expected);
                let actual_warnings = warnings(&actual_node);
                validate_warnings(row, &expected_warnings, &actual_warnings);
                assert!(
                    equal_except_warnings(&expected, &actual_node),
                    "{} complete envelope",
                    row.id
                );
            } else {
                assert!(
                    expected.equal(&actual_node),
                    "{} complete JSON (opaque integers/float types)",
                    row.id
                );
            }
        } else if row.safe_human {
            let expected = std::str::from_utf8(&reference)
                .unwrap()
                .strip_suffix('\n')
                .unwrap();
            let safe = human(expected, false);
            let ascii = human(&safe, true);
            assert!(
                actual.out == format!("{safe}\n").as_bytes()
                    || actual.out == format!("{ascii}\n").as_bytes()
            );
            assert_eq!(actual.err, self.corpus.bytes(&row.stderr, self.run));
        } else {
            assert_eq!(actual.out, reference, "{} human stdout", row.id);
            if secondary {
                let reference_err = self.corpus.bytes(&row.stderr, self.run);
                let reference_warnings: Vec<_> = std::str::from_utf8(&reference_err)
                    .unwrap()
                    .lines()
                    .filter_map(|s| s.strip_prefix("[WARN] "))
                    .map(str::to_owned)
                    .collect();
                let text = std::str::from_utf8(&actual.err).unwrap();
                assert!(text.lines().all(|s| s.starts_with("[WARN] ")));
                let actual_warnings = text
                    .lines()
                    .map(|s| s.strip_prefix("[WARN] ").unwrap().to_owned())
                    .collect::<Vec<_>>();
                validate_warnings(row, &reference_warnings, &actual_warnings);
            } else {
                assert_eq!(actual.err, self.corpus.bytes(&row.stderr, self.run));
            }
        }
    }
    fn after(
        &mut self,
        row: &Row,
        before: &BTreeMap<String, io::Fact>,
        actual: &BTreeMap<String, io::Fact>,
    ) {
        self.metadata(row, actual);
        let expected = self.tree(&row.output);
        let optional_lock = row.lock_allowed && !before.contains_key("state/.workspace.lock");
        check_tree(actual, &expected, optional_lock);
        for (name, fact) in actual {
            if optional_lock && name == "state/.workspace.lock" {
                assert_eq!(
                    (fact.kind.as_str(), fact.mode, fact.data.as_slice()),
                    ("file", 0o600, b"".as_slice())
                );
                continue;
            }
            let old = before.get(name);
            let transition = &row.transition[name];
            assert_eq!(
                old.is_some_and(|o| o.inode == fact.inode),
                transition.inode_same,
                "{} inode {name}",
                row.id
            );
            if fact.kind == "file" {
                assert_eq!(
                    old.is_some_and(|o| o.mtime == fact.mtime),
                    transition.mtime_same,
                    "{} mtime {name}",
                    row.id
                );
            }
        }
        if let Some(old) = before.get("logs/events.jsonl") {
            if let Some(new) = actual.get("logs/events.jsonl") {
                assert_eq!(old.inode, new.inode);
                assert!(new.data.starts_with(&old.data), "history prefix rewritten");
            }
        }
        if row.scenario.starts_with("snapshot-preflight/") {
            assert!(!actual.contains_key("state/.workspace.lock"));
        }
        if row.scenario.starts_with("missing-logs-parent/") {
            assert!(
                actual.contains_key("logs/events.jsonl")
                    && !actual.contains_key("logs/messages.jsonl")
            );
        }
    }
    fn run(&mut self, row: &Row, binary: &Path) {
        self.revisions(row);
        let input = self.tree(&row.input);
        let before = io::files(&self.root);
        check_tree(&before, &input, false);
        let _held: Vec<_> = ["state/tasks.json", "dashboard.md"]
            .iter()
            .filter_map(|p| File::open(self.root.join(p)).ok())
            .collect();
        let actual = if row.closed_stdout.unwrap_or(false) {
            closed_stdout(self.command(binary, row), self.run)
        } else {
            io::Process::spawn(&mut self.command(binary, row), self.run).finish()
        };
        let after = io::files(&self.root);
        self.after(row, &before, &after);
        self.result(row, &actual);
    }
}

fn create(root: &Path, path: &str, entry: &Expected) {
    let path = root.join(path);
    match entry.kind.as_str() {
        "dir" => fs::create_dir_all(&path).unwrap(),
        "file" => fs::write(&path, &entry.data).unwrap(),
        "link" => symlink(OsString::from_vec(entry.data.clone()), &path).unwrap(),
        _ => panic!("unsupported fixture type"),
    }
    if entry.kind != "link" {
        fs::set_permissions(path, fs::Permissions::from_mode(entry.mode)).unwrap();
    }
}
fn check_tree(actual: &BTreeMap<String, io::Fact>, expected: &Tree, optional_lock: bool) {
    let names = |names: Vec<String>| {
        names
            .into_iter()
            .filter(|p| !(optional_lock && p == "state/.workspace.lock"))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        names(actual.keys().cloned().collect()),
        names(expected.keys().cloned().collect()),
        "complete task-writer namespace"
    );
    for (name, entry) in expected {
        if optional_lock && name == "state/.workspace.lock" && !actual.contains_key(name) {
            continue;
        }
        let fact = &actual[name];
        assert_eq!(
            (&fact.kind, fact.mode, fact.links),
            (&entry.kind, entry.mode, entry.links),
            "type/mode/link count {name}"
        );
        assert_eq!(
            io::sha(&fact.data),
            io::sha(&entry.data),
            "complete reference bytes {name}"
        );
    }
}
fn validate_metadata(value: &str, kind: &str) {
    if kind == "clock" {
        assert!(matches!(value.len(), 25 | 32));
        let record = serde_json::json!({"ts":value});
        io::metadata(&record, "ts");
    } else {
        let hex = kind == "hex_uuid";
        assert!(hex || kind == "uuid");
        if hex {
            assert_eq!(value.len(), 32);
            assert!(
                value
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            );
            assert_eq!(&value[12..13], "4");
            assert!(matches!(&value[16..17], "8" | "9" | "a" | "b"));
        } else {
            io::metadata(&serde_json::json!({"event_id":value}), "event_id");
        }
    }
}
fn validate_warnings(row: &Row, expected: &[String], actual: &[String]) {
    assert_eq!(actual.len(), expected.len(), "{} warning count", row.id);
    for (expected, actual) in expected.iter().zip(actual) {
        let label = if row.scenario.contains("events-corrupt") {
            "history incomplete"
        } else {
            "dashboard stale"
        };
        let prefix = if row.after_view.is_some() {
            "Ledger task"
        } else {
            "Task"
        };
        assert!(expected.starts_with(&format!("{prefix} committed; {label}: ")));
        let suffix = actual
            .strip_prefix(&format!("{prefix} committed; {label}: "))
            .expect("exact secondary warning class");
        assert!(json::semantic(
            if row.scenario.contains("goal-utf8") {
                "utf.?8|decode|invalid.*text"
            } else {
                "line|json|parse|decode"
            },
            suffix
        ));
    }
}
fn equal_except_warnings(a: &Node, b: &Node) -> bool {
    match (&a.kind, &b.kind) {
        (Kind::Object(a), Kind::Object(b)) => {
            a.len() == b.len()
                && a.iter().all(|(k, v)| {
                    b.get(k).is_some_and(|o| {
                        if k == "warnings" {
                            true
                        } else {
                            equal_except_warnings(v, o)
                        }
                    })
                })
        }
        (Kind::Array(a), Kind::Array(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(a, b)| equal_except_warnings(a, b))
        }
        _ => a.equal(b),
    }
}
fn human(text: &str, ascii: bool) -> String {
    let mut result = String::new();
    for c in text.chars() {
        if c < ' ' || ('\u{7f}'..='\u{9f}').contains(&c) || (ascii && c > '\u{7f}') {
            match c {
                '\n' => result.push_str("\\n"),
                '\r' => result.push_str("\\r"),
                '\t' => result.push_str("\\t"),
                '\u{08}' => result.push_str("\\b"),
                '\u{0c}' => result.push_str("\\f"),
                _ => {
                    for unit in c.encode_utf16(&mut [0; 2]) {
                        result.push_str(&format!("\\u{unit:04x}"));
                    }
                }
            }
        } else {
            result.push(c);
        }
    }
    result
}

fn os_lock(path: &Path) -> File {
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .mode(0o600)
        .open(path)
        .unwrap();
    assert_eq!(unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) }, 0);
    file
}
fn auxiliary_args(corpus: &Corpus, argv: &Value, run: &Path) -> Vec<OsString> {
    argv.as_array()
        .unwrap()
        .iter()
        .map(|arg| {
            if let Some(text) = arg.get("text") {
                OsString::from(corpus.bind(text.as_str().unwrap(), run))
            } else {
                OsString::from_vec(io::replace(
                    &STANDARD.decode(arg["bytes"].as_str().unwrap()).unwrap(),
                    TOKEN.as_bytes(),
                    run.as_os_str().as_bytes(),
                ))
            }
        })
        .collect()
}
fn stop(process: &mut io::Process) {
    assert_eq!(
        unsafe { libc::kill(-(process.id() as i32), libc::SIGSTOP) },
        0
    );
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let mut status = 0;
        let result = unsafe {
            libc::waitpid(
                process.id() as i32,
                &mut status,
                libc::WUNTRACED | libc::WNOHANG,
            )
        };
        if result > 0 {
            assert!(libc::WIFSTOPPED(status));
            break;
        }
        assert_eq!(result, 0);
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(5));
    }
}
fn ordered(corpus: &Corpus, case: &Case, binary: &Path, run: &Path) {
    let aux = case.auxiliary.as_ref().unwrap();
    let mut graph = Graph::new(corpus, run, aux["cwd"].as_str().unwrap());
    graph.install(aux["input"].as_str().unwrap());
    let commands = aux["commands"].as_array().unwrap();
    if let Some(intent) = aux.get("intent") {
        fs::write(
            corpus.bind(intent["path"].as_str().unwrap(), run),
            corpus.bytes(intent["blob"].as_str().unwrap(), run),
        )
        .unwrap();
    }
    let held = os_lock(&graph.root.join("state/.workspace.lock"));
    let before = io::files(&graph.root);
    let writer = if case.category == "prepare-lock" {
        &commands[1]
    } else {
        &commands[0]
    };
    let mut command = io::command(binary, run, &graph.root);
    command.args(auxiliary_args(corpus, writer, run));
    let mut child = io::Process::spawn(&mut command, run);
    io::wait_open(&mut child, &graph.root.join("state/.workspace.lock"));
    std::thread::sleep(Duration::from_millis(60));
    assert!(child.pending());
    stop(&mut child);
    assert_eq!(
        io::files(&graph.root),
        before,
        "queued writer had premature effects"
    );
    drop(held);
    let mut producer = io::command(binary, run, &graph.root);
    if case.category == "prepare-lock" {
        producer.args(auxiliary_args(corpus, &commands[0], run));
    } else {
        let expected = graph.tree(aux["input"].as_str().unwrap());
        let revision = format!(
            "tasks-sha256:{}",
            io::sha(&expected["state/tasks.json"].data)
        );
        producer.args([
            "state",
            "import-tasks",
            graph.root.to_str().unwrap(),
            "--expect-revision",
            &revision,
            "--json",
        ]);
    }
    let result = io::Process::spawn(&mut producer, run).finish();
    assert_eq!(result.code, 0, "native queue producer: {:?}", result.err);
    let published = io::files(&graph.root);
    assert_eq!(
        published["state/.workspace.lock"],
        before["state/.workspace.lock"]
    );
    assert_eq!(
        unsafe { libc::kill(-(child.id() as i32), libc::SIGCONT) },
        0
    );
    let result = child.finish();
    assert_eq!(result.code, 1);
    assert!(result.out.is_empty());
    assert!(json::semantic(
        if case.category == "prepare-lock" {
            "prepared.*attempt|prepared_attempt"
        } else {
            "request.?id|request_key"
        },
        std::str::from_utf8(&result.err).unwrap()
    ));
    assert_eq!(
        io::files(&graph.root),
        published,
        "queued writer overwrote newly published authority"
    );
}

fn race(corpus: &Corpus, case: &Case, binary: &Path, run: &Path) {
    let aux = case.auxiliary.as_ref().unwrap();
    let mut graph = Graph::new(corpus, run, aux["cwd"].as_str().unwrap());
    graph.install(aux["input"].as_str().unwrap());
    let held = os_lock(&graph.root.join("state/.workspace.lock"));
    let before = io::files(&graph.root);
    let _retained: Vec<_> = ["state/tasks.json", "dashboard.md"]
        .iter()
        .map(|p| File::open(graph.root.join(p)).unwrap())
        .collect();
    let mut children = Vec::new();
    for argv in aux["commands"].as_array().unwrap() {
        let mut command = io::command(binary, run, &graph.root);
        command.args(auxiliary_args(corpus, argv, run));
        children.push(io::Process::spawn(&mut command, run));
    }
    for child in &mut children {
        io::wait_open(child, &graph.root.join("state/.workspace.lock"));
        assert!(child.pending());
    }
    std::thread::sleep(Duration::from_millis(60));
    assert!(children.iter_mut().all(io::Process::pending));
    assert_eq!(io::files(&graph.root), before);
    drop(held);
    let results: Vec<_> = children.into_iter().map(io::Process::finish).collect();
    let kind = case.label.split('/').nth(1).unwrap();
    let count = results.len();
    let mut codes: Vec<_> = results.iter().map(|r| r.code).collect();
    codes.sort();
    assert_eq!(
        codes,
        if matches!(kind, "adds" | "same-key") {
            vec![0; count]
        } else {
            vec![0, 1]
        }
    );
    let nodes: Vec<_> = results
        .iter()
        .map(|r| (r.code == 0).then(|| Node::parse(&r.out)))
        .collect();
    let frozen = |node: &Node| node.optional("result").unwrap_or(node).clone();
    let after = io::files(&graph.root);
    let events: Vec<_> = after["logs/events.jsonl"]
        .data
        .split(|b| *b == b'\n')
        .filter(|s| !s.is_empty())
        .map(Node::parse)
        .collect();
    let mutations: Vec<_> = events
        .iter()
        .filter(|e| e.optional("mutation_id").is_some())
        .collect();
    let effects = if kind == "adds" { count } else { 1 };
    assert_eq!(mutations.len(), effects);
    assert_eq!(
        events
            .iter()
            .map(|e| e.get("event_id").text())
            .collect::<BTreeSet<_>>()
            .len(),
        events.len()
    );
    assert_eq!(
        mutations
            .iter()
            .map(|e| e.get("mutation_id").text())
            .collect::<BTreeSet<_>>()
            .len(),
        effects
    );
    let tasks = Node::parse(&after["state/tasks.json"].data);
    assert_eq!(
        tasks.items().len(),
        if kind == "CAS" { 1 } else { 1 + effects }
    );
    assert_eq!(
        tasks
            .items()
            .iter()
            .map(|t| t.get("id").text())
            .collect::<BTreeSet<_>>()
            .len(),
        tasks.items().len()
    );
    let mut order = Vec::new();
    for event in &mutations {
        let matches: Vec<_> = nodes
            .iter()
            .enumerate()
            .filter_map(|(i, n)| {
                n.as_ref()
                    .filter(|n| {
                        frozen(n).get("mutation_id").text() == event.get("mutation_id").text()
                            && !n
                                .optional("delivery")
                                .is_some_and(|d| d.get("replayed").boolean())
                    })
                    .map(|_| i)
            })
            .collect();
        assert_eq!(matches.len(), 1);
        order.push(matches[0]);
    }
    for i in 0..count {
        if !order.contains(&i) {
            order.push(i);
        }
    }
    let variant = aux["variants"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| {
            v["order"]
                .as_array()
                .unwrap()
                .iter()
                .map(|n| n.as_u64().unwrap() as usize)
                .collect::<Vec<_>>()
                == order
        })
        .unwrap();
    let operations = variant["operations"].as_array().unwrap();
    assert_eq!(operations.len(), count + 1);
    for id in &operations[..count] {
        let row = &corpus.rows[id.as_str().unwrap()];
        graph.metadata(row, &after);
    }
    // Derive every intermediate hash before checking reports referencing an
    // earlier frame. Reading native digests is never an expected-value shortcut.
    for id in &operations[..count] {
        let row = &corpus.rows[id.as_str().unwrap()];
        graph.revisions(row);
        graph.tree(&row.output);
    }
    for (index, id) in order.iter().zip(operations) {
        graph.result(&corpus.rows[id.as_str().unwrap()], &results[*index]);
    }
    let last = &corpus.rows[operations[count - 1].as_str().unwrap()];
    let expected = graph.tree(&last.output);
    check_tree(&after, &expected, false);
    assert_eq!(
        after["state/.workspace.lock"],
        before["state/.workspace.lock"]
    );
    assert_eq!(
        after["logs/events.jsonl"].inode,
        before["logs/events.jsonl"].inode
    );
    assert!(
        after["logs/events.jsonl"]
            .data
            .starts_with(&before["logs/events.jsonl"].data)
    );
    if kind == "same-key" {
        assert!(frozen(nodes[0].as_ref().unwrap()).equal(&frozen(nodes[1].as_ref().unwrap())));
        let mut replayed: Vec<_> = nodes
            .iter()
            .map(|n| {
                n.as_ref()
                    .unwrap()
                    .get("delivery")
                    .get("replayed")
                    .boolean()
            })
            .collect();
        replayed.sort();
        assert_eq!(replayed, vec![false, true]);
        death_replay(
            &mut graph,
            &corpus.rows[operations[count - 1].as_str().unwrap()],
            binary,
        );
    }
    if matches!(kind, "CAS" | "changed-binding") {
        let failed = results.iter().find(|r| r.code == 1).unwrap();
        assert!(json::semantic(
            if kind == "CAS" {
                "revision"
            } else {
                "binding|request.*conflict"
            },
            std::str::from_utf8(&failed.err).unwrap()
        ));
    }
    graph.run(&corpus.rows[operations[count].as_str().unwrap()], binary);
}

fn death_replay(graph: &mut Graph<'_>, row: &Row, binary: &Path) {
    let lock_path = graph.root.join("state/.workspace.lock");
    let guard =
        coven::storage::WorkspaceGuard::acquire(&graph.root, Duration::from_secs(2)).unwrap();
    let independent = OpenOptions::new()
        .read(true)
        .write(true)
        .open(&lock_path)
        .unwrap();
    assert_eq!(
        unsafe { libc::flock(independent.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) },
        -1
    );
    assert_eq!(
        std::io::Error::last_os_error().raw_os_error(),
        Some(libc::EWOULDBLOCK)
    );
    drop(guard);
    assert_eq!(
        unsafe { libc::flock(independent.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) },
        0
    );
    drop(independent);
    let entered = graph.run.join("task-holder-entered");
    let release = graph.run.join("task-holder-release");
    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .args([
            "--exact",
            "integration_tasks_writers_os_holder",
            "--ignored",
            "--nocapture",
        ])
        .env_clear()
        .env("TMPDIR", graph.run)
        .env("INTEGRATION_WORKSPACE_HOLD", &lock_path)
        .env("INTEGRATION_WORKSPACE_ENTERED", &entered)
        .env("INTEGRATION_WORKSPACE_RELEASE", release);
    let mut holder = io::Process::spawn(&mut command, graph.run);
    let deadline = Instant::now() + Duration::from_secs(5);
    while !entered.exists() {
        assert!(holder.pending() && Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(5));
    }
    let before = io::files(&graph.root);
    let mut replay = io::Process::spawn(&mut graph.command(binary, row), graph.run);
    io::wait_open(&mut replay, &lock_path);
    std::thread::sleep(Duration::from_millis(60));
    assert!(replay.pending());
    assert_eq!(io::files(&graph.root), before);
    holder.kill();
    let result = replay.finish();
    graph.result(row, &result);
    assert_eq!(
        io::files(&graph.root),
        before,
        "replay after holder death added effects"
    );
}

fn profile(corpus: &Corpus, case: &Case, binary: &Path, run: &Path) {
    let aux = case.auxiliary.as_ref().unwrap();
    let mut graph = Graph::new(corpus, run, aux["cwd"].as_str().unwrap());
    graph.install(aux["input"].as_str().unwrap());
    let before = io::files(&graph.root);
    let mut command = io::command(binary, run, &graph.root);
    command.args(auxiliary_args(corpus, &aux["commands"][0], run));
    let result = io::Process::spawn(&mut command, run).finish();
    assert_eq!(result.code, 1);
    assert!(result.out.is_empty());
    assert!(json::semantic(
        if case.category == "native-source-profile" {
            "profile|limit|too_large|too_many"
        } else {
            "utf.?8|unicode|profile"
        },
        std::str::from_utf8(&result.err).unwrap()
    ));
    assert_eq!(io::files(&graph.root), before);
}

fn closed_stdout(mut command: Command, run: &Path) -> io::Streams {
    use std::os::unix::process::CommandExt;
    let mut descriptors = [0; 2];
    assert_eq!(unsafe { libc::pipe(descriptors.as_mut_ptr()) }, 0);
    unsafe {
        libc::close(descriptors[0]);
    }
    let writer = unsafe { File::from_raw_fd(descriptors[1]) };
    let err = tempfile::NamedTempFile::new_in(run).unwrap();
    let mut child = command
        .stdin(Stdio::null())
        .stdout(writer)
        .stderr(err.reopen().unwrap())
        .process_group(0)
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(20);
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if Instant::now() >= deadline {
            unsafe {
                libc::kill(-(child.id() as i32), libc::SIGKILL);
            }
            child.wait().unwrap();
            panic!("writer closed stdout deadline");
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    let err = fs::read(err.path()).unwrap();
    std::str::from_utf8(&err).unwrap();
    io::Streams {
        code: status.code().expect("writer must not die by SIGPIPE"),
        out: Vec::new(),
        err,
    }
}

pub fn run(binary: &Path) {
    json_guards();
    let corpus = Corpus::load();
    let temporary = io::tempdir("integration-tasks-writers-native-");
    let run = temporary.path();
    fs::create_dir(run.join("home")).unwrap();
    let mut completed = BTreeMap::new();
    for case in &corpus.cases {
        if case.operations.is_empty() {
            match case.category.as_str() {
                "mixed-race" => race(&corpus, case, binary, run),
                "prepare-lock" | "queued-import" => ordered(&corpus, case, binary, run),
                "native-source-profile" | "native-argument-profile" => {
                    profile(&corpus, case, binary, run)
                }
                _ => panic!("unconverted original case {}", case.id),
            }
        } else {
            let first = &corpus.rows[&case.operations[0]];
            let mut graph = Graph::new(&corpus, run, &first.cwd);
            graph.revisions(first);
            graph.install(&first.input);
            let mut previous: Option<&Row> = None;
            for id in &case.operations {
                let row = &corpus.rows[id];
                assert_eq!(row.scenario, case.id);
                if let Some(previous) = previous {
                    graph.revisions(row);
                    graph.delta(&previous.output, &row.input);
                }
                graph.run(row, binary);
                previous = Some(row);
            }
        }
        *completed.entry(case.category.clone()).or_insert(0usize) += 1;
    }
    for guard in &corpus.guards {
        let first = &corpus.rows[&guard.operations[0]];
        let mut graph = Graph::new(&corpus, run, &first.cwd);
        graph.revisions(first);
        graph.install(&first.input);
        for id in &guard.operations {
            graph.run(&corpus.rows[id], binary);
        }
    }
    assert_eq!(completed, corpus.counts);
    assert_eq!(completed.values().sum::<usize>(), 262);
    println!(
        "task_writer_cases=262 categories={completed:?}; two additional real closed-stdout/receipt-replay guards"
    );
}

fn json_guards() {
    let equal = |a: &[u8], b: &[u8]| Node::parse(a).equal(&Node::parse(b));
    assert!(!equal(b"1", b"1.0"));
    assert!(!equal(b"false", b"0"));
    assert!(!equal(b"-0.0", b"0.0"));
    assert!(equal(b"-0", b"0"));
    assert!(!equal(b"18446744073709551617", b"18446744073709551618"));
    assert!(equal(b"2.9802322387695312e-08", b"2.9802322387695312e-8"));
    assert!(equal(br#"{"z":1,"a":2}"#, br#"{"a":2,"z":1}"#));
    let duplicate = br#"{"title":"old","title":"new"}"#;
    assert_eq!(Node::parse(duplicate).get("title").text(), "new");
    assert_ne!(io::sha(duplicate), io::sha(br#"{"title":"new"}"#));
    assert!(equal(b" \t\r\n{\"x\": \t\r\n0} \t\r\n", br#"{"x":0}"#));
    for raw in [
        b"\x0c{}".as_slice(),
        b"{\"x\":\x0c0}",
        b"{}\x0c",
        b"\x0b{}",
        b"{\"x\":\x0b0}",
        b"{}\x0b",
    ] {
        assert!(
            std::panic::catch_unwind(|| Node::parse(raw)).is_err(),
            "invalid JSON whitespace accepted: {raw:?}"
        );
    }
}
