//! Verified historical SDK requests and raw protocol fixtures, never an oracle
//! implemented with the native ledger encoder. Also shared by confirmation.
// Each test binary uses a different subset of this shared fixture API.
#![allow(dead_code)]
use base64::{Engine, engine::general_purpose::STANDARD};
use coven::{ledger, values::Value as AuthorityValue};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::CString,
    fs::{self, File, OpenOptions},
    io::Write,
    os::{
        fd::AsRawFd,
        unix::{
            ffi::OsStrExt,
            fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
        },
    },
    path::{Component, Path, PathBuf},
    time::{Duration, Instant},
};

const PIN: &str = "a6ab8bfa27a069e21bb6126c1a40f453b5dae252";

pub fn sha(raw: &[u8]) -> String {
    format!("{:x}", Sha256::digest(raw))
}

#[derive(Deserialize)]
struct Envelope {
    id: String,
    json: String,
    sha256: String,
}

#[derive(Deserialize)]
struct Blob {
    length: usize,
    chunks: Vec<String>,
}

#[derive(Deserialize)]
struct Source {
    schema_version: u32,
    historical_commit: String,
    kind: String,
    total: usize,
    counts: BTreeMap<String, usize>,
    cases: Vec<Envelope>,
    trees: BTreeMap<String, String>,
    blobs: BTreeMap<String, Blob>,
    chunks: BTreeMap<String, String>,
    locks: Vec<LockCase>,
    original_stdout: String,
}

#[derive(Deserialize)]
pub struct Request {
    pub kind: String,
    pub label: String,
    pub expected: String,
    pub category: String,
    pub operation: Option<String>,
    pub token: Option<String>,
    pub roundtrip: Option<bool>,
    pub wrapped: Option<bool>,
    pub api: Option<String>,
    pub task: Option<String>,
    pub action: Option<String>,
}

#[derive(Deserialize)]
pub struct View {
    pub revision: String,
    pub tasks: String,
    pub projection: String,
    pub workspace_id: String,
    pub epoch_id: String,
}

#[derive(Deserialize)]
pub struct Roundtrip {
    pub input: String,
    pub view: View,
    pub resumed_revision: String,
}

#[derive(Deserialize)]
pub struct Row {
    pub id: String,
    original_json: String,
    pub request: Request,
    pub input: String,
    input_oracle: String,
    pub output: String,
    pub python_result: String,
    pub view: Option<View>,
    pub baseline_payload: Option<String>,
    pub roundtrip: Option<Roundtrip>,
    pub python_readback_verified: Option<bool>,
    pub action_output: Option<String>,
}

#[derive(Deserialize)]
pub struct LockCase {
    pub id: String,
    pub name: String,
    pub action: String,
    pub input: String,
    pub output: String,
    pub reverse: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
struct Entry {
    path: PathBuf,
    kind: String,
    mode: u32,
    mtime_ns: i64,
    blob: Option<String>,
    target: Option<PathBuf>,
}

pub struct Corpus {
    pub rows: Vec<Row>,
    pub counts: BTreeMap<String, usize>,
    pub locks: Vec<LockCase>,
    trees: BTreeMap<String, Vec<Entry>>,
    blobs: BTreeMap<String, Vec<u8>>,
}

pub fn field<'a>(value: &'a AuthorityValue, key: &str) -> &'a AuthorityValue {
    value.as_object().unwrap().get(key).unwrap()
}
pub fn text<'a>(value: &'a AuthorityValue, key: &str) -> &'a str {
    field(value, key).as_str().unwrap()
}

fn relative(path: &Path) {
    assert!(!path.as_os_str().is_empty());
    assert!(
        path.components()
            .all(|part| matches!(part, Component::CurDir | Component::Normal(_)))
    );
}

pub fn tempdir() -> tempfile::TempDir {
    let base = std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").unwrap()).join(".cache"))
        .join("agent-test-runs")
        .canonicalize()
        .expect("disk-backed agent-test-runs cache");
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
        assert!(u128::from(information.f_bavail) * information.f_bsize as u128 > 128 * 1024 * 1024);
    }
    tempfile::Builder::new()
        .prefix("integration-authority-sdk-")
        .tempdir_in(base)
        .unwrap()
}

impl Corpus {
    pub fn load(kind: &str) -> Self {
        let (raw, provenance): (&[u8], &[u8]) = match kind {
            "activation" => (
                include_bytes!("../retirement/fixtures/integration_authority_activation.json"),
                include_bytes!(
                    "../retirement/fixtures/integration_authority_activation_provenance.json"
                ),
            ),
            "confirmation" => (
                include_bytes!("../retirement/fixtures/integration_authority_confirmation.json"),
                include_bytes!(
                    "../retirement/fixtures/integration_authority_confirmation_provenance.json"
                ),
            ),
            _ => panic!("unknown SDK corpus"),
        };
        let provenance: serde_json::Value = serde_json::from_slice(provenance).unwrap();
        assert_eq!(provenance["historical_commit"], PIN);
        assert_eq!(provenance["corpus_sha256"].as_str().unwrap(), sha(raw));
        assert_eq!(
            provenance["source_sha256"]
                .as_object()
                .unwrap()
                .keys()
                .filter(|p| p.starts_with("runner/"))
                .count(),
            25
        );
        let source: Source = serde_json::from_slice(raw).unwrap();
        assert_eq!(source.schema_version, 1);
        assert_eq!(source.historical_commit, PIN);
        assert_eq!(source.kind, kind);
        let total = if kind == "activation" { 133 } else { 95 };
        assert_eq!(source.total, total);
        assert_eq!(source.cases.len(), total);
        let expected_counts: BTreeMap<String, usize> = if kind == "activation" {
            vec![
                ("abort:ok", 20),
                ("abort:refusal", 7),
                ("import:ok", 14),
                ("import:prepared", 4),
                ("import:profile", 4),
                ("import:refusal", 18),
                ("resume:ok", 17),
                ("resume:prepared", 4),
                ("resume:refusal", 45),
            ]
        } else {
            vec![
                ("Confirmed", 24),
                ("ActiveConfirmedClear", 30),
                ("DisabledObserved", 2),
                ("prepared_attempt_blocks_mutation", 6),
                ("invalid", 31),
                ("native_profile", 1),
                ("absent", 1),
            ]
        }
        .into_iter()
        .map(|(category, count)| (category.to_owned(), count))
        .collect();
        assert_eq!(source.counts, expected_counts);
        let chunks: BTreeMap<_, _> = source
            .chunks
            .into_iter()
            .map(|(hash, raw)| {
                let bytes = STANDARD.decode(raw).unwrap();
                assert_eq!(sha(&bytes), hash);
                assert!(bytes.len() <= 4096);
                (hash, bytes)
            })
            .collect();
        let blobs: BTreeMap<_, _> = source
            .blobs
            .into_iter()
            .map(|(hash, blob)| {
                assert!(blob.length <= 32 * 1024 * 1024);
                let raw: Vec<_> = blob
                    .chunks
                    .iter()
                    .flat_map(|key| chunks[key].iter().copied())
                    .collect();
                assert_eq!(raw.len(), blob.length);
                assert_eq!(sha(&raw), hash);
                (hash, raw)
            })
            .collect();
        let trees: BTreeMap<_, _> = source
            .trees
            .into_iter()
            .map(|(hash, json)| {
                assert_eq!(sha(json.as_bytes()), hash);
                let entries: Vec<Entry> = serde_json::from_str(&json).unwrap();
                assert_eq!(entries[0].path, Path::new("."));
                assert_eq!(entries[0].kind, "directory");
                let mut paths = BTreeMap::new();
                for entry in &entries {
                    relative(&entry.path);
                    assert_eq!(entry.mode & !0o7777, 0);
                    if entry.path != Path::new(".") {
                        let parent = entry.path.parent().unwrap();
                        let parent = if parent.as_os_str().is_empty() {
                            Path::new(".")
                        } else {
                            parent
                        };
                        assert_eq!(paths.get(parent).map(String::as_str), Some("directory"));
                    }
                    assert!(
                        paths
                            .insert(entry.path.clone(), entry.kind.clone())
                            .is_none()
                    );
                    match entry.kind.as_str() {
                        "file" => assert!(blobs.contains_key(entry.blob.as_ref().unwrap())),
                        "symlink" => {
                            entry.target.as_ref().unwrap();
                        }
                        "directory" | "fifo" => {}
                        _ => panic!("unknown captured namespace kind"),
                    }
                }
                (hash, entries)
            })
            .collect();
        let original: Vec<serde_json::Value> = blobs[&source.original_stdout]
            .split(|b| *b == b'\n')
            .filter(|line| !line.is_empty())
            .map(|line| serde_json::from_slice(line).unwrap())
            .collect();
        assert_eq!(original.len(), total + 1);
        assert_eq!(original[total]["kind"], "summary");
        let manifest = provenance["scenario_manifest"].as_array().unwrap();
        assert_eq!(manifest.len(), total);
        let mut counts = BTreeMap::<String, usize>::new();
        let rows: Vec<Row> = source
            .cases
            .into_iter()
            .enumerate()
            .map(|(index, envelope)| {
                assert_eq!(envelope.id, format!("{kind}-{:03}", index + 1));
                assert_eq!(sha(envelope.json.as_bytes()), envelope.sha256);
                let parsed: serde_json::Value = serde_json::from_str(&envelope.json).unwrap();
                let row: Row = serde_json::from_str(&envelope.json).unwrap();
                assert_eq!(row.id, envelope.id);
                let mut emitted: serde_json::Value =
                    serde_json::from_str(&row.original_json).unwrap();
                assert_eq!(emitted, original[index]);
                assert_eq!(
                    Path::new(emitted["path"].as_str().unwrap())
                        .file_name()
                        .unwrap(),
                    format!("case-{:03}", index + 1).as_str()
                );
                emitted.as_object_mut().unwrap().remove("path");
                assert_eq!(emitted, parsed["request"]);
                let mut expected_manifest = parsed["request"].clone();
                expected_manifest
                    .as_object_mut()
                    .unwrap()
                    .insert("id".into(), row.id.clone().into());
                assert_eq!(&expected_manifest, &manifest[index]);
                assert_eq!(row.request.kind, "case");
                match row.request.expected.as_str() {
                    "profile" => {
                        assert_eq!(kind, "activation");
                        assert_eq!(row.request.category, "import:profile");
                    }
                    "profile_refusal" => {
                        assert_eq!(kind, "confirmation");
                        assert_eq!(row.python_result, "ActiveConfirmedClear");
                        assert_eq!(row.request.category, "native_profile");
                    }
                    expected => assert_eq!(row.python_result, expected),
                }
                for tree in [&row.input, &row.input_oracle, &row.output] {
                    assert!(trees.contains_key(tree));
                }
                if let Some(tree) = &row.action_output {
                    assert!(trees.contains_key(tree));
                }
                if let Some(view) = &row.view {
                    validate_view(view, &blobs);
                }
                if let Some(roundtrip) = &row.roundtrip {
                    assert!(trees.contains_key(&roundtrip.input));
                    validate_view(&roundtrip.view, &blobs);
                    assert_eq!(
                        roundtrip.resumed_revision,
                        row.view.as_ref().unwrap().revision
                    );
                }
                if kind == "activation" {
                    assert_eq!(row.request.roundtrip, Some(row.roundtrip.is_some()));
                }
                if let Some(payload) = &row.baseline_payload {
                    assert!(blobs.contains_key(payload));
                }
                *counts.entry(row.request.category.clone()).or_default() += 1;
                row
            })
            .collect();
        assert_eq!(counts, source.counts);
        assert_eq!(source.locks.len(), 3);
        let mut lock_ids = BTreeSet::new();
        for lock in &source.locks {
            assert!(lock_ids.insert(&lock.id));
            assert_eq!(lock.id, format!("{kind}-lock-{}", lock.name));
            assert!(trees.contains_key(&lock.input) && trees.contains_key(&lock.output));
            if let Some(reverse) = &lock.reverse {
                assert!(trees.contains_key(reverse));
            }
        }
        Self {
            rows,
            counts,
            locks: source.locks,
            trees,
            blobs,
        }
    }

    pub fn blob(&self, key: &str) -> &[u8] {
        &self.blobs[key]
    }

    pub fn install(&self, root: &Path, tree: &str) {
        fs::create_dir(root).unwrap();
        for entry in &self.trees[tree] {
            self.create(root, entry);
        }
        for entry in self.trees[tree].iter().rev() {
            let path = CString::new(root.join(&entry.path).as_os_str().as_bytes()).unwrap();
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
                        path.as_ptr(),
                        times.as_ptr(),
                        libc::AT_SYMLINK_NOFOLLOW,
                    )
                },
                0
            );
        }
        self.assert_tree(root, tree);
    }

    fn create(&self, root: &Path, entry: &Entry) {
        let path = root.join(&entry.path);
        match entry.kind.as_str() {
            "directory" if entry.path != Path::new(".") => fs::create_dir(&path).unwrap(),
            "directory" => {}
            "file" => fs::write(&path, self.blob(entry.blob.as_ref().unwrap())).unwrap(),
            "symlink" => std::os::unix::fs::symlink(entry.target.as_ref().unwrap(), &path).unwrap(),
            "fifo" => {
                let name = CString::new(path.as_os_str().as_bytes()).unwrap();
                assert_eq!(
                    unsafe { libc::mkfifo(name.as_ptr(), entry.mode as libc::mode_t) },
                    0
                );
            }
            _ => unreachable!(),
        }
        if entry.kind != "symlink" {
            fs::set_permissions(path, fs::Permissions::from_mode(entry.mode)).unwrap();
        }
    }

    /// Explicit historical protocol mutation window, not a production writer or
    /// a race outcome. Keep untouched inode identities, especially the lock/root.
    pub fn apply_delta(&self, root: &Path, before: &str, after: &str) {
        self.assert_tree(root, before);
        let old: BTreeMap<_, _> = self.trees[before]
            .iter()
            .map(|e| (e.path.clone(), e))
            .collect();
        let new: BTreeMap<_, _> = self.trees[after]
            .iter()
            .map(|e| (e.path.clone(), e))
            .collect();
        for entry in self.trees[before]
            .iter()
            .rev()
            .filter(|entry| !new.contains_key(&entry.path))
        {
            let path = root.join(&entry.path);
            if entry.kind == "directory" {
                fs::remove_dir(path).unwrap();
            } else {
                fs::remove_file(path).unwrap();
            }
        }
        for entry in &self.trees[after] {
            if let Some(previous) = old.get(&entry.path) {
                assert_eq!(
                    previous.kind, entry.kind,
                    "fixture mutation changed path type"
                );
                if entry.kind == "file" && previous.blob != entry.blob {
                    fs::write(
                        root.join(&entry.path),
                        self.blob(entry.blob.as_ref().unwrap()),
                    )
                    .unwrap();
                }
                if previous.mode != entry.mode && entry.kind != "symlink" {
                    fs::set_permissions(
                        root.join(&entry.path),
                        fs::Permissions::from_mode(entry.mode),
                    )
                    .unwrap();
                }
                assert_eq!(previous.target, entry.target);
            } else {
                self.create(root, entry);
            }
        }
        self.assert_tree(root, after);
    }

    pub fn assert_tree(&self, root: &Path, tree: &str) {
        self.assert_expected(
            root,
            self.trees[tree]
                .iter()
                .map(|entry| {
                    (
                        entry.path.clone(),
                        (
                            entry.kind.clone(),
                            entry.mode,
                            entry.blob.as_ref().map(|key| self.blob(key).to_vec()),
                            entry.target.clone(),
                        ),
                    )
                })
                .collect(),
        );
    }

    fn assert_expected(
        &self,
        root: &Path,
        expected: BTreeMap<PathBuf, (String, u32, Option<Vec<u8>>, Option<PathBuf>)>,
    ) {
        fn visit(
            root: &Path,
            path: &Path,
            actual: &mut BTreeMap<PathBuf, (String, u32, Option<Vec<u8>>, Option<PathBuf>)>,
        ) {
            let metadata = fs::symlink_metadata(path).unwrap();
            let kind = metadata.file_type();
            let name = if kind.is_dir() {
                "directory"
            } else if kind.is_file() {
                "file"
            } else if kind.is_symlink() {
                "symlink"
            } else {
                use std::os::unix::fs::FileTypeExt;
                assert!(kind.is_fifo());
                "fifo"
            };
            let relative = path.strip_prefix(root).unwrap();
            let relative = if relative.as_os_str().is_empty() {
                Path::new(".")
            } else {
                relative
            };
            actual.insert(
                relative.to_owned(),
                (
                    name.into(),
                    metadata.mode() & 0o7777,
                    kind.is_file().then(|| fs::read(path).unwrap()),
                    kind.is_symlink().then(|| fs::read_link(path).unwrap()),
                ),
            );
            if kind.is_dir() {
                for child in fs::read_dir(path).unwrap() {
                    visit(root, &child.unwrap().path(), actual);
                }
            }
        }
        let mut actual = BTreeMap::new();
        visit(root, root, &mut actual);
        // Avoid dumping resource-sized byte vectors on a mismatch.
        assert_eq!(
            actual.keys().collect::<Vec<_>>(),
            expected.keys().collect::<Vec<_>>(),
            "namespace slots"
        );
        for (path, (kind, mode, bytes, link)) in expected {
            let entry = &actual[&path];
            assert_eq!(
                (&entry.0, entry.1, &entry.3),
                (&kind, mode, &link),
                "type/mode/link: {path:?}"
            );
            assert_eq!(
                entry.2.as_deref().map(sha),
                bytes.as_deref().map(sha),
                "raw bytes: {path:?}"
            );
        }
    }

    pub fn check_view(&self, root: &Path, expected: &View, ids: Option<(&str, &str)>) -> String {
        let view = ledger::read(root).unwrap().unwrap();
        let revision = match ids {
            Some((workspace, epoch)) => expected
                .revision
                .replace(&expected.workspace_id, workspace)
                .replace(&expected.epoch_id, epoch),
            None => expected.revision.clone(),
        };
        assert_eq!(view.revision(), revision);
        assert_eq!(
            view.tasks().canonical().unwrap(),
            self.blob(&expected.tasks)
        );
        assert_eq!(
            view.projection_bytes().unwrap(),
            self.blob(&expected.projection)
        );
        revision
    }

    pub fn check_activation(
        &self,
        root: &Path,
        row: &Row,
        archive: Option<&Path>,
    ) -> Option<(String, String)> {
        let operation = row.request.operation.as_deref().unwrap();
        let mut expected: BTreeMap<_, _> = self.trees[&row.output]
            .iter()
            .map(|entry| {
                (
                    entry.path.clone(),
                    (
                        entry.kind.clone(),
                        entry.mode,
                        entry.blob.as_ref().map(|key| self.blob(key).to_vec()),
                        entry.target.clone(),
                    ),
                )
            })
            .collect();
        let mut ids = None;
        if operation == "import" {
            let view = row.view.as_ref().unwrap();
            let marker: serde_json::Value =
                serde_json::from_slice(&fs::read(root.join(ledger::MARKER)).unwrap()).unwrap();
            let workspace = marker["workspace_id"].as_str().unwrap();
            let epoch = marker["epoch_id"].as_str().unwrap();
            uuid4(workspace);
            uuid4(epoch);
            assert_ne!(workspace, epoch);
            let old_base = Path::new(ledger::DIRECTORY).join(&view.epoch_id);
            let new_base = Path::new(ledger::DIRECTORY).join(epoch);
            // Explicit native contract from the original mode probes. Historical
            // Python mkdir requested 0755; native requests 0700 for exactly these
            // three new slots, never for existing directories or raw backups.
            for path in [
                PathBuf::from(ledger::DIRECTORY),
                old_base.clone(),
                old_base.join("frames"),
            ] {
                let entry = expected.get_mut(&path).unwrap();
                assert_eq!(entry.0, "directory");
                entry.1 = 0o700;
            }
            let patch_ids = |raw: &[u8]| -> Vec<u8> {
                std::str::from_utf8(raw)
                    .unwrap()
                    .replace(&view.workspace_id, workspace)
                    .replace(&view.epoch_id, epoch)
                    .into_bytes()
            };
            let frame_path = old_base.join("frames/00000000000000000000.frame");
            let manifest_path = old_base.join("manifest.json");
            let old_frame = expected[&frame_path].2.as_ref().unwrap().clone();
            let old_manifest = expected[&manifest_path].2.as_ref().unwrap().clone();
            let payload = self.blob(row.baseline_payload.as_ref().unwrap());
            let new_payload = patch_ids(payload);
            assert_eq!(payload.len(), new_payload.len());
            let frame = replace_once(
                &patch_ids(&old_frame),
                &format!("\"sha256\":\"{}\"", sha(payload)),
                &format!("\"sha256\":\"{}\"", sha(&new_payload)),
            );
            let manifest = replace_once(&patch_ids(&old_manifest), &sha(&old_frame), &sha(&frame));
            let marker_path = Path::new(ledger::MARKER);
            let old_marker = expected[marker_path].2.as_ref().unwrap();
            let marker = replace_once(
                &replace_once(&patch_ids(old_marker), &sha(&old_frame), &sha(&frame)),
                &sha(&old_manifest),
                &sha(&manifest),
            );
            expected.get_mut(&frame_path).unwrap().2 = Some(frame);
            expected.get_mut(&manifest_path).unwrap().2 = Some(manifest);
            expected.get_mut(marker_path).unwrap().2 = Some(marker);
            expected = expected
                .into_iter()
                .map(|(path, entry)| {
                    (
                        path.strip_prefix(&old_base)
                            .map(|tail| new_base.join(tail))
                            .unwrap_or(path),
                        entry,
                    )
                })
                .collect();
            ids = Some((workspace.to_owned(), epoch.to_owned()));
        } else if operation == "abort" {
            let actual = archive.unwrap();
            let archived = expected
                .keys()
                .find(|path| {
                    path.parent() == Some(Path::new("state"))
                        && path
                            .file_name()
                            .unwrap()
                            .to_string_lossy()
                            .starts_with("task-ledger-aborted-")
                })
                .unwrap()
                .clone();
            expected = expected
                .into_iter()
                .map(|(path, entry)| {
                    (
                        path.strip_prefix(&archived)
                            .map(|tail| actual.join(tail))
                            .unwrap_or(path),
                        entry,
                    )
                })
                .collect();
        }
        self.assert_expected(root, expected);
        ids
    }
}

fn validate_view(view: &View, blobs: &BTreeMap<String, Vec<u8>>) {
    assert!(blobs.contains_key(&view.tasks) && blobs.contains_key(&view.projection));
    assert_eq!(
        sha(&blobs[&view.tasks]),
        view.revision.rsplit(':').next().unwrap()
    );
    assert!(view.revision.starts_with(&format!(
        "tasks-ledger:v1:{}:{}:",
        view.workspace_id, view.epoch_id
    )));
}

fn replace_once(raw: &[u8], old: &str, new: &str) -> Vec<u8> {
    let text = std::str::from_utf8(raw).unwrap();
    assert_eq!(
        text.matches(old).count(),
        1,
        "pinned metadata slot must be unique"
    );
    text.replacen(old, new, 1).into_bytes()
}

pub fn uuid4(id: &str) {
    assert_eq!(id.len(), 32);
    assert!(
        id.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    );
    assert_eq!(id.as_bytes()[12], b'4');
    assert!(matches!(id.as_bytes()[16], b'8' | b'9' | b'a' | b'b'));
}

pub fn lock_state(root: &Path, expected: &str) {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(root.join("state/.workspace.lock"))
        .unwrap();
    assert!(file.metadata().unwrap().is_file());
    let status = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    if expected == "busy" {
        assert_eq!(status, -1);
        assert_eq!(
            std::io::Error::last_os_error().kind(),
            std::io::ErrorKind::WouldBlock
        );
    } else {
        assert_eq!(expected, "clear");
        assert_eq!(status, 0);
    }
}

pub fn wait(path: &Path) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !path.exists() {
        assert!(Instant::now() < deadline, "IPC timeout: {}", path.display());
        std::thread::sleep(Duration::from_millis(10));
    }
}

pub fn correlation(root: &Path, token: &str) -> String {
    let metadata = fs::metadata(root.join("state/.workspace.lock")).unwrap();
    format!("{token}:{}:{}", metadata.dev(), metadata.ino())
}

pub fn signal(ipc: &Path, name: &str, expected: &str) {
    wait(&ipc.join(name));
    assert_eq!(fs::read_to_string(ipc.join(name)).unwrap(), expected);
}

fn publish_with(ipc: &Path, name: &str, contents: &str, during_write: impl FnOnce()) {
    let mut temporary = tempfile::Builder::new()
        .prefix(&format!(".{name}."))
        .suffix(".tmp")
        .tempfile_in(ipc)
        .unwrap();
    let split = contents.len() / 2;
    temporary.write_all(&contents.as_bytes()[..split]).unwrap();
    during_write();
    temporary.write_all(&contents.as_bytes()[split..]).unwrap();
    // into_temp_path closes the file before the same-directory atomic rename.
    let temporary = temporary.into_temp_path();
    fs::rename(&temporary, ipc.join(name)).unwrap();
}

fn publish(ipc: &Path, name: &str, contents: &str) {
    publish_with(ipc, name, contents, || {});
}

fn delayed_publication_control(ipc: &Path, expected: &str) {
    const NAME: &str = "atomic-publication-control";
    let (started_tx, started_rx) = std::sync::mpsc::channel();
    let (complete_tx, complete_rx) = std::sync::mpsc::channel();
    std::thread::scope(|scope| {
        let observer = scope.spawn(move || {
            started_tx.send(()).unwrap();
            signal(ipc, NAME, expected);
            complete_tx.send(()).unwrap();
        });
        started_rx.recv_timeout(Duration::from_secs(20)).unwrap();
        publish_with(ipc, NAME, expected, || {
            std::thread::sleep(Duration::from_millis(40));
            assert!(
                !ipc.join(NAME).exists(),
                "partial IPC payload was published"
            );
            assert!(matches!(
                complete_rx.try_recv(),
                Err(std::sync::mpsc::TryRecvError::Empty)
            ));
        });
        complete_rx.recv_timeout(Duration::from_secs(20)).unwrap();
        observer.join().unwrap();
    });
}

/// Entered only by the driver's ignored, exact self-exec test. The blocking
/// owner is independent of WorkspaceGuard and never inherits its descriptor.
pub fn contender(kind: &str) {
    let root = PathBuf::from(std::env::var_os("COVEN_AUTHORITY_CONTENDER_ROOT").unwrap());
    let ipc = PathBuf::from(std::env::var_os("COVEN_AUTHORITY_CONTENDER_IPC").unwrap());
    let token = std::env::var("COVEN_AUTHORITY_CONTENDER_TOKEN").unwrap();
    let stage = std::env::var("COVEN_AUTHORITY_CONTENDER_STAGE").unwrap();
    // Validate the complete corpus before taking any lock, including in child
    // processes. No malformed manifest can enter a protocol mutation window.
    let corpus = Corpus::load(kind);
    let lock = corpus.locks.iter().find(|lock| lock.name == token).unwrap();
    assert!(matches!(stage.as_str(), "forward" | "reverse"));
    let file: File = OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(root.join("state/.workspace.lock"))
        .unwrap();
    let held = file.metadata().unwrap();
    let named = fs::metadata(root.join("state/.workspace.lock")).unwrap();
    assert!(held.is_file());
    assert_eq!((held.dev(), held.ino()), (named.dev(), named.ino()));
    let protocol = correlation(&root, &token);
    delayed_publication_control(&ipc, &protocol);
    publish(&ipc, "waiting", &protocol);
    let first = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    if first != 0 {
        assert_eq!(
            std::io::Error::last_os_error().kind(),
            std::io::ErrorKind::WouldBlock
        );
        publish(&ipc, "busy", &protocol);
        assert_eq!(unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) }, 0);
    }
    publish(&ipc, "ready", &protocol);
    wait(&ipc.join("release"));
    if stage == "forward" {
        corpus.apply_delta(&root, &lock.input, &lock.output);
    } else {
        assert_eq!(stage, "reverse");
        if let Some(reverse) = &lock.reverse {
            corpus.apply_delta(&root, &lock.output, reverse);
        }
    }
    publish(&ipc, "mutated", &protocol);
    // Drop closes only this owner's descriptor. Parent additionally checks death
    // release by killing/reaping a separate acquired owner without a release IPC.
}
