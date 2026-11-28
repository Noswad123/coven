//! Inspection-owned, disk-backed opaque fixture and child-process support.
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::CString,
    fs::{self, File, OpenOptions},
    io::Read,
    os::unix::{
        ffi::OsStrExt,
        fs::{FileTypeExt, MetadataExt, PermissionsExt, symlink},
        process::CommandExt,
    },
    path::{Component, Path, PathBuf},
    process::{Child, Command, ExitStatus, Stdio},
    thread,
    time::{Duration, Instant},
};

pub const LIMIT: u64 = 32 * 1024 * 1024 + 1;

#[derive(Deserialize)]
#[serde(untagged)]
pub enum Segment {
    Literal { literal: String },
    Repeat { repeat: String, count: usize },
}

#[derive(Deserialize)]
pub struct Recipe {
    pub bytes: usize,
    pub segments: Vec<Segment>,
}

#[derive(Deserialize, Serialize)]
#[serde(untagged)]
pub enum Binding {
    Root { root_relative: PathBuf },
    Literal { literal: String },
}

impl Binding {
    pub fn resolve(&self, root: &Path) -> PathBuf {
        match self {
            Self::Root { root_relative } => {
                relative(root_relative);
                root.join(root_relative)
            }
            Self::Literal { literal } => PathBuf::from(literal),
        }
    }
}

#[derive(Deserialize, Serialize)]
pub struct Runtime {
    pub template: String,
    pub encoding: String,
    pub workspace: PathBuf,
    pub kind: String,
}

#[derive(Deserialize, Serialize)]
pub struct Node {
    pub path: PathBuf,
    pub mode: u32,
    pub kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub blob: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target: Option<Binding>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub runtime: Option<Runtime>,
}

pub fn sha(raw: &[u8]) -> String {
    format!("{:x}", Sha256::digest(raw))
}

pub fn relative(path: &Path) {
    assert!(
        path.components()
            .all(|part| matches!(part, Component::Normal(_))),
        "unsafe fixture path: {path:?}"
    );
}

pub fn ascii(text: &str) -> String {
    let mut result = String::new();
    for character in text.chars() {
        if character < '\u{7f}' {
            result.push(character);
        } else {
            let mut units = [0; 2];
            for unit in character.encode_utf16(&mut units) {
                result.push_str(&format!("\\u{unit:04x}"));
            }
        }
    }
    result
}

pub fn metadata_bytes<T: Serialize>(value: &T) -> Vec<u8> {
    fn ordered(value: serde_json::Value) -> serde_json::Value {
        match value {
            serde_json::Value::Object(object) => serde_json::to_value(
                object
                    .into_iter()
                    .map(|(key, value)| (key, ordered(value)))
                    .collect::<BTreeMap<_, _>>(),
            )
            .unwrap(),
            serde_json::Value::Array(items) => {
                serde_json::Value::Array(items.into_iter().map(ordered).collect())
            }
            other => other,
        }
    }
    let ordered = ordered(serde_json::to_value(value).unwrap());
    (ascii(&serde_json::to_string(&ordered).unwrap()) + "\n").into_bytes()
}

pub fn bytes(blobs: &BTreeMap<String, Recipe>, key: &str) -> Vec<u8> {
    let recipe = &blobs[key];
    assert!(recipe.bytes <= 128 * 1024 * 1024);
    let mut raw = Vec::with_capacity(recipe.bytes);
    for segment in &recipe.segments {
        match segment {
            Segment::Literal { literal } => raw.extend(STANDARD.decode(literal).unwrap()),
            Segment::Repeat { repeat, count } => {
                let unit = STANDARD.decode(repeat).unwrap();
                assert!(!unit.is_empty());
                let length = unit.len().checked_mul(*count).unwrap();
                assert!(length <= recipe.bytes.saturating_sub(raw.len()));
                if unit.len() == 1 {
                    raw.resize(raw.len() + length, unit[0]);
                } else {
                    raw.extend_from_slice(&unit.repeat(*count));
                }
            }
        }
        assert!(raw.len() <= recipe.bytes);
    }
    assert_eq!(raw.len(), recipe.bytes);
    assert_eq!(sha(&raw), key, "literal historical byte-recipe hash");
    raw
}

pub fn install(
    nodes: &BTreeMap<String, Node>,
    tree: &[String],
    blobs: &BTreeMap<String, Recipe>,
    root: &Path,
) {
    let mut paths = BTreeSet::new();
    for key in tree {
        let node = &nodes[key];
        relative(&node.path);
        assert!(paths.insert(node.path.clone()));
        let path = root.join(&node.path);
        match node.kind.as_str() {
            "directory" => fs::create_dir(&path).unwrap(),
            "file" => {
                let raw = if let Some(runtime) = &node.runtime {
                    relative(&runtime.workspace);
                    let workspace = root.join(&runtime.workspace);
                    let info = fs::metadata(&workspace).unwrap();
                    assert!(info.is_dir());
                    let template = String::from_utf8(bytes(blobs, &runtime.template)).unwrap();
                    for token in ["${WORKSPACE_JSON}", "${DEVICE}", "${INODE}"] {
                        assert_eq!(template.matches(token).count(), 1);
                    }
                    let text = template
                        .replace(
                            "${WORKSPACE_JSON}",
                            &ascii(&serde_json::to_string(workspace.to_str().unwrap()).unwrap()),
                        )
                        .replace("${DEVICE}", &info.dev().to_string())
                        .replace("${INODE}", &info.ino().to_string());
                    let value: serde_json::Value = serde_json::from_str(text.trim_end()).unwrap();
                    assert_eq!(
                        value,
                        serde_json::json!({"version": 1, "action": "runtime_launch", "workspace_id": "a".repeat(32),
                        "epoch_id": "b".repeat(32), "location": {"root": workspace, "device": info.dev(), "inode": info.ino()}, "head": null, "claims": {}})
                    );
                    let raw = match runtime.encoding.as_str() {
                        "ascii" => {
                            assert!(text.is_ascii());
                            text.into_bytes()
                        }
                        "utf-8-sig" => [b"\xef\xbb\xbf".as_slice(), text.as_bytes()].concat(),
                        "utf-16" => {
                            let mut raw = vec![0xff, 0xfe];
                            for unit in text.encode_utf16() {
                                raw.extend(unit.to_le_bytes());
                            }
                            raw
                        }
                        encoding => panic!("unexpected historical encoding: {encoding}"),
                    };
                    match runtime.kind.as_str() {
                        "input" => {
                            assert!(raw.len() > 8 * 1024 * 1024 && raw.len() < 16 * 1024 * 1024)
                        }
                        "utf8-bom" => assert!(raw.starts_with(b"\xef\xbb\xbf")),
                        "utf16" => assert!(raw.starts_with(b"\xff\xfe")),
                        kind => panic!("unexpected profile: {kind}"),
                    }
                    raw
                } else {
                    bytes(blobs, node.blob.as_ref().unwrap())
                };
                fs::write(path, raw).unwrap();
            }
            "symlink" => symlink(node.target.as_ref().unwrap().resolve(root), &path).unwrap(),
            "fifo" => {
                let name = CString::new(path.as_os_str().as_bytes()).unwrap();
                assert_eq!(
                    unsafe { libc::mkfifo(name.as_ptr(), node.mode as libc::mode_t) },
                    0
                );
            }
            kind => panic!("unknown fixture object: {kind}"),
        }
        if node.kind != "symlink" {
            fs::set_permissions(root.join(&node.path), fs::Permissions::from_mode(node.mode))
                .unwrap();
        }
    }
    assert!(paths.contains(Path::new("")));
}

#[derive(PartialEq, Eq, Debug)]
pub struct Identity {
    mode: u32,
    device: u64,
    inode: u64,
    modified: (i64, i64),
    evidence: String,
}

pub fn inventory(root: &Path) -> BTreeMap<PathBuf, Identity> {
    fn visit(root: &Path, path: &Path, result: &mut BTreeMap<PathBuf, Identity>) {
        let info = fs::symlink_metadata(path).unwrap();
        let kind = info.file_type();
        let evidence = if kind.is_symlink() {
            format!("link:{:?}", fs::read_link(path).unwrap())
        } else if kind.is_dir() {
            "directory".to_owned()
        } else if kind.is_file() {
            let mut file = File::open(path).unwrap();
            let mut digest = Sha256::new();
            let mut buffer = [0; 65536];
            loop {
                let length = file.read(&mut buffer).unwrap();
                if length == 0 {
                    break;
                }
                digest.update(&buffer[..length]);
            }
            format!("file:{}:{:x}", info.len(), digest.finalize())
        } else {
            assert!(kind.is_fifo());
            format!("fifo:{}", info.rdev())
        };
        result.insert(
            path.strip_prefix(root).unwrap().to_path_buf(),
            Identity {
                mode: info.mode(),
                device: info.dev(),
                inode: info.ino(),
                modified: (info.mtime(), info.mtime_nsec()),
                evidence,
            },
        );
        if kind.is_dir() {
            for entry in fs::read_dir(path).unwrap() {
                visit(root, &entry.unwrap().path(), result);
            }
        }
    }
    let mut result = BTreeMap::new();
    visit(root, root, &mut result);
    result
}

pub struct Directory(Option<tempfile::TempDir>);
impl Directory {
    pub fn path(&self) -> &Path {
        self.0.as_ref().unwrap().path()
    }
    pub fn child(&self) -> Self {
        Self(Some(
            tempfile::Builder::new()
                .prefix("case-")
                .tempdir_in(self.path())
                .unwrap(),
        ))
    }
}
impl Drop for Directory {
    fn drop(&mut self) {
        if let Some(directory) = self.0.take() {
            let path = directory.path().to_path_buf();
            if let Err(error) = directory.close() {
                eprintln!("inspection cleanup failed for {path:?}: {error}");
                assert!(thread::panicking(), "owned inspection cleanup failed");
            }
        }
    }
}

pub fn disk_run() -> Directory {
    let base = std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").unwrap()).join(".cache"))
        .join("agent-test-runs")
        .canonicalize()
        .expect("parent must provide disk-backed agent-test-runs");
    assert!(!base.starts_with("/tmp") && !base.starts_with("/dev/shm"));
    #[cfg(target_os = "linux")]
    {
        let name = CString::new(base.as_os_str().as_bytes()).unwrap();
        let mut info = std::mem::MaybeUninit::<libc::statfs>::uninit();
        assert_eq!(unsafe { libc::statfs(name.as_ptr(), info.as_mut_ptr()) }, 0);
        let info = unsafe { info.assume_init() };
        assert_ne!(info.f_type, libc::TMPFS_MAGIC);
        assert!(u128::from(info.f_bavail) * info.f_bsize as u128 > 1024 * 1024 * 1024);
    }
    Directory(Some(
        tempfile::Builder::new()
            .prefix("integration-execution-inspection-")
            .tempdir_in(base)
            .unwrap(),
    ))
}

struct Process(Child);
impl Drop for Process {
    fn drop(&mut self) {
        unsafe { libc::kill(-(self.0.id() as i32), libc::SIGKILL) };
        let _ = self.0.wait();
    }
}

pub fn environment(command: &mut Command, temporary: &Path) {
    command
        .env_clear()
        .env("PATH", "")
        .env("PYTHONPATH", "")
        .env("LANG", "C.UTF-8")
        .env("COVEN_MULTIPLEXER", "")
        .env("PYTHONDONTWRITEBYTECODE", "1")
        .env("TMPDIR", temporary);
}

pub fn execute(
    mut command: Command,
    log: &Path,
    timeout: u64,
    extra: Option<&Path>,
) -> (ExitStatus, Vec<u8>, Vec<u8>, Duration) {
    let stdout = log.with_extension("stdout");
    let stderr = log.with_extension("stderr");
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
                rlim_cur: LIMIT as libc::rlim_t,
                rlim_max: LIMIT as libc::rlim_t,
            };
            if libc::setrlimit(libc::RLIMIT_FSIZE, &limit) == 0 {
                Ok(())
            } else {
                Err(std::io::Error::last_os_error())
            }
        });
    }
    let started = Instant::now();
    let mut child = Process(command.spawn().unwrap());
    let status = loop {
        assert!(
            started.elapsed() < Duration::from_secs(timeout),
            "inspection child timeout"
        );
        assert!(fs::metadata(&stdout).unwrap().len() <= LIMIT);
        assert!(fs::metadata(&stderr).unwrap().len() <= 65536);
        if let Some(extra) = extra {
            if let Ok(info) = fs::metadata(extra) {
                assert!(info.len() <= LIMIT);
            }
        }
        if let Some(status) = child.0.try_wait().unwrap() {
            break status;
        }
        thread::sleep(Duration::from_millis(5));
    };
    drop(child);
    assert!(fs::metadata(&stdout).unwrap().len() <= LIMIT);
    assert!(fs::metadata(&stderr).unwrap().len() <= 65536);
    if let Some(extra) = extra {
        if let Ok(info) = fs::metadata(extra) {
            assert!(info.len() <= LIMIT);
        }
    }
    (
        status,
        fs::read(stdout).unwrap(),
        fs::read(stderr).unwrap(),
        started.elapsed(),
    )
}
