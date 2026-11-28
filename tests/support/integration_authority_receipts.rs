//! Historical receipt inputs, with integrity/ID checks before any SDK call.
use base64::{Engine, engine::general_purpose::STANDARD};
use coven::values::{self, Profile, Value};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::CString,
    fs,
    os::unix::{ffi::OsStrExt, fs::PermissionsExt},
    path::{Component, Path, PathBuf},
};

const CORPUS: &[u8] = include_bytes!("../retirement/fixtures/integration_authority_receipts.json");
const PROVENANCE: &[u8] =
    include_bytes!("../retirement/fixtures/integration_authority_receipts_provenance.json");
const PIN: &str = "a6ab8bfa27a069e21bb6126c1a40f453b5dae252";

#[derive(Deserialize)]
struct Row {
    id: String,
    row_base64: String,
    row_sha256: String,
}

#[derive(Deserialize)]
struct Workspace {
    inventory_base64: String,
    sha256: String,
}

#[derive(Deserialize)]
struct Corpus {
    schema_version: u32,
    historical_commit: String,
    cases: Vec<Row>,
    workspaces: BTreeMap<String, Workspace>,
    original_stdout_base64: String,
    original_stdout_sha256: String,
    summary: Summary,
}

#[derive(Deserialize)]
struct Summary {
    counts: BTreeMap<String, usize>,
    total: usize,
}

#[derive(Deserialize)]
struct Provenance {
    schema_version: u32,
    historical_commit: String,
    corpus_sha256: String,
    cases: usize,
    row_ids: Vec<String>,
    row_sha256: BTreeMap<String, String>,
    workspace_sha256: BTreeMap<String, String>,
}

#[derive(Deserialize)]
struct Entry {
    path: PathBuf,
    mode: u32,
    kind: String,
    base64: Option<String>,
    sha256: Option<String>,
    target: Option<PathBuf>,
    captured_mtime_ns: i64,
}

fn sha(raw: &[u8]) -> String {
    format!("{:x}", Sha256::digest(raw))
}

fn field<'a>(value: &'a Value, name: &str) -> &'a Value {
    value.as_object().unwrap().get(name).unwrap()
}

fn text<'a>(value: &'a Value, name: &str) -> &'a str {
    field(value, name).as_str().unwrap()
}

fn relative(path: &Path) {
    assert!(!path.as_os_str().is_empty());
    assert!(
        path.components()
            .all(|part| matches!(part, Component::Normal(_) | Component::CurDir))
    );
}

pub fn tempdir() -> tempfile::TempDir {
    let base = std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").unwrap()).join(".cache"))
        .join("agent-test-runs")
        .canonicalize()
        .expect("parent gate must provide the disk-backed agent-test-runs cache");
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
        assert_ne!(
            information.f_type,
            libc::TMPFS_MAGIC,
            "RAM-backed fixture cache"
        );
        assert!(u128::from(information.f_bavail) * information.f_bsize as u128 > 64 * 1024 * 1024);
    }
    tempfile::Builder::new()
        .prefix("integration-authority-receipts-")
        .tempdir_in(base)
        .unwrap()
}

pub fn counts() -> BTreeMap<String, usize> {
    BTreeMap::from([
        ("conflict".into(), 16),
        ("invalid_binding".into(), 38),
        ("invalid_key".into(), 8),
        ("no_authority".into(), 2),
        ("read_error".into(), 6),
        ("result".into(), 25),
    ])
}

pub fn install(root: &Path) -> Vec<Value> {
    let provenance: Provenance = serde_json::from_slice(PROVENANCE).unwrap();
    assert_eq!(provenance.schema_version, 1);
    assert_eq!(provenance.historical_commit, PIN);
    assert_eq!(sha(CORPUS), provenance.corpus_sha256);
    let corpus: Corpus = serde_json::from_slice(CORPUS).unwrap();
    assert_eq!(corpus.schema_version, 1);
    assert_eq!(corpus.historical_commit, PIN);
    assert_eq!(corpus.cases.len(), 95);
    assert_eq!(provenance.cases, 95);
    assert_eq!(corpus.summary.total, 95);
    assert_eq!(corpus.summary.counts, counts());
    assert_eq!(provenance.row_sha256.len(), 95);
    let ids: Vec<_> = (1..=95)
        .map(|ordinal| format!("receipt-{ordinal:03}"))
        .collect();
    assert_eq!(provenance.row_ids, ids);
    assert_eq!(
        corpus.cases.iter().map(|row| &row.id).collect::<Vec<_>>(),
        ids.iter().collect::<Vec<_>>()
    );
    let original_stdout = STANDARD.decode(&corpus.original_stdout_base64).unwrap();
    assert_eq!(sha(&original_stdout), corpus.original_stdout_sha256);
    let original: Vec<Value> = original_stdout
        .split(|byte| *byte == b'\n')
        .filter(|line| !line.is_empty())
        .map(|line| values::parse(line, Profile::Authority).unwrap())
        .collect();
    assert_eq!(original.len(), 96);
    assert_eq!(text(&original[95], "kind"), "summary");
    let mut actual_counts = BTreeMap::<String, usize>::new();
    let rows: Vec<_> = corpus
        .cases
        .iter()
        .enumerate()
        .map(|(index, row)| {
            let raw = STANDARD.decode(&row.row_base64).unwrap();
            assert_eq!(sha(&raw), row.row_sha256);
            assert_eq!(row.row_sha256, provenance.row_sha256[&row.id]);
            // Parse authority-bearing fields without serde/f64 integer narrowing.
            let value = values::parse(&raw, Profile::Authority).unwrap();
            assert_eq!(text(&value, "id"), row.id);
            assert_eq!(text(&value, "kind"), "case");
            relative(Path::new(text(&value, "workspace")));
            assert!(corpus.workspaces.contains_key(text(&value, "workspace")));
            for (name, expected) in original[index].as_object().unwrap().entries() {
                if name == "path" {
                    assert_eq!(
                        Path::new(expected.as_str().unwrap()).file_name(),
                        Path::new(text(&value, "workspace")).file_name()
                    );
                } else {
                    assert_eq!(
                        field(&value, name).canonical().unwrap(),
                        expected.canonical().unwrap(),
                        "original row {} field {name}",
                        row.id
                    );
                }
            }
            *actual_counts
                .entry(text(&value, "status").to_owned())
                .or_default() += 1;
            value
        })
        .collect();
    assert_eq!(actual_counts, counts());
    assert_eq!(corpus.workspaces.len(), 17);
    assert_eq!(provenance.workspace_sha256.len(), 17);

    // Validate ALL inventory bytes and namespace slots before materializing any
    // fixture, and before the caller can enter a production read/lookup.
    let inventories: Vec<_> = corpus
        .workspaces
        .iter()
        .map(|(name, workspace)| {
            relative(Path::new(name));
            let raw = STANDARD.decode(&workspace.inventory_base64).unwrap();
            assert_eq!(sha(&raw), workspace.sha256);
            assert_eq!(workspace.sha256, provenance.workspace_sha256[name]);
            let entries: Vec<Entry> = serde_json::from_slice(&raw).unwrap();
            assert_eq!(entries.first().unwrap().path, Path::new("."));
            assert_eq!(entries.first().unwrap().kind, "directory");
            let mut paths = BTreeSet::new();
            for entry in &entries {
                relative(&entry.path);
                assert!(paths.insert(entry.path.clone()));
                assert_eq!(entry.mode & !0o7777, 0);
                match entry.kind.as_str() {
                    "file" => assert_eq!(
                        sha(&STANDARD.decode(entry.base64.as_ref().unwrap()).unwrap()),
                        *entry.sha256.as_ref().unwrap()
                    ),
                    "directory" | "fifo" => {}
                    "symlink" => assert!(!entry.target.as_ref().unwrap().is_absolute()),
                    _ => panic!("unknown historical file kind"),
                }
            }
            (name, entries)
        })
        .collect();
    for (name, entries) in inventories {
        let workspace = root.join(name);
        fs::create_dir(&workspace).unwrap();
        for entry in &entries {
            let path = workspace.join(&entry.path);
            match entry.kind.as_str() {
                "directory" if entry.path != Path::new(".") => fs::create_dir(&path).unwrap(),
                "directory" => {}
                "file" => fs::write(
                    &path,
                    STANDARD.decode(entry.base64.as_ref().unwrap()).unwrap(),
                )
                .unwrap(),
                "symlink" => {
                    std::os::unix::fs::symlink(entry.target.as_ref().unwrap(), &path).unwrap()
                }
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
        // Restore captured mtimes after descendants, without opening poisoned
        // FIFOs or following symlinks. Inode identity is measured on the newly
        // materialized tree, then protected by the caller's complete inventory.
        for entry in entries.iter().rev() {
            let path = CString::new(workspace.join(&entry.path).as_os_str().as_bytes()).unwrap();
            let times = [
                libc::timespec {
                    tv_sec: 0,
                    tv_nsec: libc::UTIME_OMIT,
                },
                libc::timespec {
                    tv_sec: (entry.captured_mtime_ns / 1_000_000_000) as libc::time_t,
                    tv_nsec: (entry.captured_mtime_ns % 1_000_000_000) as libc::c_long,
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
    }
    rows
}
