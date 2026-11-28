//! Full historical process CLI matrix. No Python/runtime/provider dependency.
//! Git setup and all contenders are live; captured race winners are not replayed.
#[path = "integration_observation_child.rs"]
mod child_io;
use base64::{Engine, engine::general_purpose::STANDARD};
use child_io::Process;
use serde_json::{Value as J, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::CString,
    fs::{self, File, OpenOptions},
    os::unix::{
        ffi::OsStrExt,
        fs::{MetadataExt, PermissionsExt, symlink},
    },
    path::{Component, Path, PathBuf},
    process::Command,
    sync::atomic::{AtomicI32, Ordering},
    time::Duration,
};

const CORPUS: &[u8] = include_bytes!("../retirement/fixtures/integration_observation_process.json");
const PROOF: &[u8] =
    include_bytes!("../retirement/fixtures/integration_observation_process_provenance.json");
const PROOF_SHA: &str = "e6b004eb2083da10312c00bd0d3bef7661b83575723651b25412d3445ab5c526";
const PIN: &str = "a6ab8bfa27a069e21bb6126c1a40f453b5dae252";
const SECRET: &[u8] = b"PRIVATE_NATIVE_TRANSCRIPT";
const STAMP: &str = "2026-10-24T12:00:00+00:00";
static INTERRUPTED: AtomicI32 = AtomicI32::new(0);

extern "C" fn interrupted(signal: i32) {
    INTERRUPTED.store(signal, Ordering::Relaxed);
}
fn interrupt_point() {
    let signal = INTERRUPTED.load(Ordering::Relaxed);
    assert_eq!(
        signal, 0,
        "process integration interrupted by signal {signal}"
    );
}
struct Signals(Vec<(i32, libc::sigaction)>);
impl Signals {
    fn install() -> Self {
        let mut guard = Self(Vec::new());
        for signal in [libc::SIGINT, libc::SIGTERM] {
            let mut action: libc::sigaction = unsafe { std::mem::zeroed() };
            action.sa_sigaction = interrupted as *const () as usize;
            assert_eq!(unsafe { libc::sigemptyset(&mut action.sa_mask) }, 0);
            let mut previous = std::mem::MaybeUninit::uninit();
            assert_eq!(
                unsafe { libc::sigaction(signal, &action, previous.as_mut_ptr()) },
                0
            );
            guard.0.push((signal, unsafe { previous.assume_init() }));
        }
        guard
    }
}
impl Drop for Signals {
    fn drop(&mut self) {
        for (signal, previous) in &self.0 {
            if unsafe { libc::sigaction(*signal, previous, std::ptr::null_mut()) } != 0 {
                eprintln!("process integration signal disposition restore failed: {signal}");
            }
        }
    }
}

fn original_counts() -> BTreeMap<String, usize> {
    serde_json::from_str(r#"{"default_executable":1,"deleted_retry":2,"djinn_observed":5,"djinn_refusal":17,
        "exact_retry":2,"explicit_flags":2,"fingerprint_precedence":1,"fresh_no_git":1,"git_exclusion":12,"help":4,
        "human":5,"human_retry":1,"immutable_conflict":8,"initialized_registration":1,"invalid_limits":10,"invalid_selector":4,
        "known_lock_uncertainty":1,"linked":1,"malformed":15,"missing_executable":1,"missing_worker":1,"no_helper":1,
        "output_limit":1,"producer_owned_folder":1,"raw_authority":6,"read":13,"readiness":4,"registration":3,
        "registration_admission":4,"required_choices":5,"same_flock_cas_native":2,"same_flock_cas_python":2,"symlink":1,
        "symlink_retry":1,"timeout":1,"transport_precedence":1,"unborn":1,"verify_exclusion":1,"visible_label":1}"#).unwrap()
}

fn text<'a>(value: &'a J, key: &str) -> &'a str {
    value[key].as_str().unwrap()
}
fn sha(raw: &[u8]) -> String {
    format!("{:x}", Sha256::digest(raw))
}
fn ascii(raw: &str) -> String {
    let mut out = String::new();
    for character in raw.chars() {
        if character < '\u{7f}' {
            out.push(character);
        } else {
            for unit in character.encode_utf16(&mut [0; 2]) {
                out.push_str(&format!("\\u{unit:04x}"));
            }
        }
    }
    out
}
fn encoded(value: &J) -> Vec<u8> {
    format!("{}\n", ascii(&serde_json::to_string(value).unwrap())).into_bytes()
}
fn locate(name: &str) -> PathBuf {
    std::env::split_paths(&std::env::var_os("PATH").unwrap())
        .map(|base| base.join(name))
        .find(|path| path.is_file())
        .unwrap_or_else(|| panic!("installed {name} required"))
        .canonicalize()
        .unwrap()
}

fn installed_rustc(temporary: &Path) -> PathBuf {
    let selected = std::env::var_os("COVEN_TEST_RUSTC")
        .or_else(|| std::env::var_os("RUSTC"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("rustc"));
    let mut compiler = if selected.components().count() == 1 {
        locate(selected.to_str().unwrap())
    } else {
        selected
            .canonicalize()
            .expect("selected installed compiler")
    };
    if compiler.file_name().unwrap() == "rustup" {
        // `which` resolves the selected installed toolchain; never run the shim
        // as rustc, which could otherwise try to install a missing toolchain.
        let mut command = Command::new(&compiler);
        command
            .args(["which", "rustc"])
            .env("RUSTUP_AUTO_INSTALL", "0")
            .env("TMPDIR", temporary);
        let (code, out, err) = Process::start(&mut command, interrupt_point).finish(10);
        assert_eq!(
            code,
            0,
            "select an installed compiler with COVEN_TEST_RUSTC/RUSTC: {}",
            String::from_utf8_lossy(&err)
        );
        compiler = PathBuf::from(std::str::from_utf8(&out).unwrap().trim())
            .canonicalize()
            .unwrap();
        assert_ne!(compiler.file_name().unwrap(), "rustup");
    }
    assert!(compiler.is_file());
    compiler
}
fn safe_relative(name: &str) -> &Path {
    let path = Path::new(name);
    assert!(
        path.components()
            .all(|part| matches!(part, Component::Normal(_) | Component::CurDir))
    );
    assert!(!name.is_empty());
    path
}

struct Run(Option<tempfile::TempDir>);
impl Run {
    fn new() -> Self {
        let base = std::env::var_os("XDG_CACHE_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").unwrap()).join(".cache"))
            .join("agent-test-runs")
            .canonicalize()
            .expect("parent must provide disk-backed fixture cache");
        assert!(!base.starts_with("/tmp") && !base.starts_with("/dev/shm"));
        #[cfg(target_os = "linux")]
        {
            let path = CString::new(base.as_os_str().as_bytes()).unwrap();
            let mut info = std::mem::MaybeUninit::<libc::statfs>::uninit();
            assert_eq!(unsafe { libc::statfs(path.as_ptr(), info.as_mut_ptr()) }, 0);
            let info = unsafe { info.assume_init() };
            assert_ne!(info.f_type, libc::TMPFS_MAGIC);
            assert_ne!(info.f_type as u32, 0x8584_58f6);
            assert!(u128::from(info.f_bavail) * info.f_bsize as u128 > 256 * 1024 * 1024);
        }
        Self(Some(
            tempfile::Builder::new()
                .prefix("integration-observation-process-")
                .tempdir_in(base)
                .unwrap(),
        ))
    }
    fn path(&self) -> &Path {
        self.0.as_ref().unwrap().path()
    }
}
impl Drop for Run {
    fn drop(&mut self) {
        if let Some(run) = self.0.take() {
            let path = run.path().to_owned();
            if let Err(error) = run.close() {
                eprintln!(
                    "owned process fixture cleanup failed at {}: {error}",
                    path.display()
                );
                if !std::thread::panicking() {
                    panic!("owned fixture cleanup failed");
                }
            }
        }
    }
}

struct Lock(File);
impl Lock {
    fn hold(path: &Path) -> Self {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .open(path)
            .unwrap();
        use std::os::fd::AsRawFd;
        assert_eq!(unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) }, 0);
        Self(file)
    }
}
impl Drop for Lock {
    fn drop(&mut self) {
        use std::os::fd::AsRawFd;
        assert_eq!(unsafe { libc::flock(self.0.as_raw_fd(), libc::LOCK_UN) }, 0);
    }
}

#[derive(Debug, PartialEq, Eq)]
struct Leaf {
    mode: u32,
    device: u64,
    inode: u64,
    mtime: Option<(i64, i64)>,
    uid: u32,
    gid: u32,
    nlink: Option<u64>,
    data: Vec<u8>,
}
fn tree(root: &Path) -> BTreeMap<String, Leaf> {
    fn visit(root: &Path, path: &Path, result: &mut BTreeMap<String, Leaf>) {
        let info = fs::symlink_metadata(path).unwrap();
        if info.is_dir() {
            let name = if path == root {
                "."
            } else {
                path.strip_prefix(root).unwrap().to_str().unwrap()
            };
            // The original tree guards file clocks. Also fence directory
            // identity/mode, without rejecting legitimate child-file creation.
            result.insert(
                name.to_owned(),
                Leaf {
                    mode: info.mode(),
                    device: info.dev(),
                    inode: info.ino(),
                    mtime: None,
                    uid: info.uid(),
                    gid: info.gid(),
                    nlink: None,
                    data: Vec::new(),
                },
            );
        }
        if info.is_dir() {
            for entry in fs::read_dir(path).unwrap() {
                visit(root, &entry.unwrap().path(), result);
            }
        } else {
            let data = if info.is_file() {
                Sha256::digest(fs::read(path).unwrap()).to_vec()
            } else {
                assert!(info.file_type().is_symlink());
                fs::read_link(path).unwrap().as_os_str().as_bytes().to_vec()
            };
            result.insert(
                path.strip_prefix(root)
                    .unwrap()
                    .to_str()
                    .unwrap()
                    .to_owned(),
                Leaf {
                    mode: info.mode(),
                    device: info.dev(),
                    inode: info.ino(),
                    mtime: Some((info.mtime(), info.mtime_nsec())),
                    uid: info.uid(),
                    gid: info.gid(),
                    nlink: Some(info.nlink()),
                    data,
                },
            );
        }
    }
    let mut result = BTreeMap::new();
    visit(root, root, &mut result);
    result
}

// Locate scalar tokens without changing original JSON ordering, whitespace,
// integer lexemes, Unicode encoding, final LF, or authority boundary padding.
fn spans(raw: &[u8]) -> BTreeMap<String, (usize, usize)> {
    fn whitespace(raw: &[u8], at: &mut usize) {
        while raw.get(*at).is_some_and(u8::is_ascii_whitespace) {
            *at += 1;
        }
    }
    fn string(raw: &[u8], at: &mut usize) -> String {
        let start = *at;
        assert_eq!(raw[*at], b'"');
        *at += 1;
        loop {
            match raw[*at] {
                b'\\' => *at += 2,
                b'"' => {
                    *at += 1;
                    break;
                }
                _ => *at += 1,
            }
        }
        serde_json::from_slice(&raw[start..*at]).unwrap()
    }
    fn value(raw: &[u8], at: &mut usize, path: String, out: &mut BTreeMap<String, (usize, usize)>) {
        whitespace(raw, at);
        let start = *at;
        if raw[*at] == b'{' {
            *at += 1;
            whitespace(raw, at);
            while raw[*at] != b'}' {
                let key = string(raw, at);
                whitespace(raw, at);
                assert_eq!(raw[*at], b':');
                *at += 1;
                value(raw, at, format!("{path}/{key}"), out);
                whitespace(raw, at);
                if raw[*at] != b',' {
                    break;
                }
                *at += 1;
                whitespace(raw, at);
            }
            assert_eq!(raw[*at], b'}');
            *at += 1;
        } else if raw[*at] == b'"' {
            string(raw, at);
            out.insert(path, (start, *at));
        } else {
            while raw
                .get(*at)
                .is_some_and(|byte| !b",}] \r\n\t".contains(byte))
            {
                *at += 1;
            }
            out.insert(path, (start, *at));
        }
    }
    let mut out = BTreeMap::new();
    let mut at = 0;
    value(raw, &mut at, String::new(), &mut out);
    out
}

fn patch_record(raw: &[u8], bound: &J) -> Vec<u8> {
    let reference: J = serde_json::from_slice(raw).unwrap();
    let fields = [
        "/registration_id",
        "/registered_at",
        "/canonical_root",
        "/git_dir",
        "/common_dir",
        "/original_request/path",
        "/original_request/base",
        "/original_request/delivery_target",
        "/delivery_target",
        "/base_commit",
        "/base_tree",
        "/filesystem/root/device",
        "/filesystem/root/inode",
        "/filesystem/git_dir/device",
        "/filesystem/git_dir/inode",
        "/filesystem/common_dir/device",
        "/filesystem/common_dir/inode",
    ];
    let positions = spans(raw);
    let mut replacements = Vec::new();
    let mut check = reference.clone();
    for pointer in fields {
        let expected = bound.pointer(pointer).unwrap();
        if reference.pointer(pointer).unwrap() != expected {
            let (start, end) = positions[pointer];
            replacements.push((start, end, serde_json::to_vec(expected).unwrap()));
            *check.pointer_mut(pointer).unwrap() = expected.clone();
        }
    }
    assert_eq!(
        &check, bound,
        "only declared authority metadata/input slots may bind"
    );
    replacements.sort_by_key(|(start, _, _)| std::cmp::Reverse(*start));
    let mut result = raw.to_vec();
    for (start, end, value) in replacements {
        result.splice(start..end, value);
    }
    let padding = raw.iter().rev().take_while(|byte| **byte == b' ').count();
    if padding > 1024 {
        while result.last() == Some(&b' ') {
            result.pop();
        }
        assert!(result.len() < raw.len());
        result.resize(raw.len(), b' ');
    }
    assert_eq!(serde_json::from_slice::<J>(&result).unwrap(), *bound);
    result
}

fn identity(path: &Path) -> J {
    let info = fs::symlink_metadata(path).unwrap();
    assert!(info.is_file());
    assert_ne!(info.mode() & 0o111, 0);
    let raw = fs::read(path).unwrap();
    json!({"device":info.dev(),"inode":info.ino(),"size":info.len(),"mtime_ns":info.mtime()*1_000_000_000+info.mtime_nsec(),"sha256":sha(&raw)})
}
fn timestamp(value: &J) {
    let value = value.as_str().unwrap();
    assert!(value.is_ascii() && value.len() >= 20 && value.len() <= 40);
    for (at, expected) in [(4, b'-'), (7, b'-'), (10, b'T'), (13, b':'), (16, b':')] {
        assert_eq!(value.as_bytes()[at], expected);
    }
    assert!(value.ends_with('Z') || value.ends_with("+00:00"));
    let number = |start, end| {
        let raw = &value[start..end];
        assert!(raw.bytes().all(|c| c.is_ascii_digit()));
        raw.parse::<u32>().unwrap()
    };
    let year = number(0, 4);
    let month = number(5, 7);
    let day = number(8, 10);
    assert!((1..=9999).contains(&year) && (1..=12).contains(&month));
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let limit = match month {
        2 => {
            if leap {
                29
            } else {
                28
            }
        }
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    };
    assert!((1..=limit).contains(&day));
    assert!(number(11, 13) < 24 && number(14, 16) < 60 && number(17, 19) < 60);
    let end = value.len() - if value.ends_with('Z') { 1 } else { 6 };
    if end > 19 {
        assert_eq!(value.as_bytes()[19], b'.');
        assert!(end > 20 && value[20..end].bytes().all(|c| c.is_ascii_digit()));
    }
}

struct Suite {
    corpus: J,
    blobs: BTreeMap<String, Vec<u8>>,
    root: PathBuf,
    binary: PathBuf,
    git: PathBuf,
    producer: PathBuf,
    cursor: Option<String>,
    records: BTreeMap<String, J>,
    revisions: BTreeMap<String, String>,
    path_aliases: BTreeMap<String, String>,
    counts: BTreeMap<String, usize>,
    races_done: bool,
    native_guards: usize,
    cli_calls: usize,
    producer_calls: usize,
}
impl Suite {
    fn root_text(&self) -> &str {
        self.root.to_str().unwrap()
    }
    fn old_root(&self) -> &str {
        text(&self.corpus, "captured_root")
    }
    fn bind(&self, value: &str) -> String {
        if let Some(suffix) = value.strip_prefix(self.old_root()) {
            format!("{}{suffix}", self.root_text())
        } else if let Some(revision) = self.revisions.get(value) {
            revision.clone()
        } else {
            value.to_owned()
        }
    }
    fn path(&self, relative: &str) -> PathBuf {
        self.root.join(safe_relative(
            self.path_aliases
                .get(relative)
                .map_or(relative, String::as_str),
        ))
    }
    fn node(&self, key: &str) -> &J {
        &self.corpus["nodes"][key]
    }
    fn entries(&self, tree: &str) -> &serde_json::Map<String, J> {
        self.corpus["trees"][tree].as_object().unwrap()
    }
    fn bytes(&self, key: &str) -> &[u8] {
        &self.blobs[key]
    }
    fn held_race_path(name: &str) -> bool {
        name.starts_with("race-pythonTrue") || name.starts_with("race-pythonFalse")
    }

    fn file_bytes(&self, name: &str, node: &J) -> Vec<u8> {
        let raw = self.bytes(text(node, "blob"));
        if name.ends_with("/state/repository.json") {
            if let Ok(record) = serde_json::from_slice::<J>(raw) {
                if let Some(id) = record["registration_id"].as_str() {
                    return patch_record(raw, &self.records[id]);
                }
            }
        }
        let mut raw = raw.to_vec();
        if name == "producer-fixture/payload" {
            let source = std::str::from_utf8(&raw);
            if let Ok(source) = source {
                let old = serde_json::to_string(self.old_root()).unwrap();
                let new = serde_json::to_string(self.root_text()).unwrap();
                let mut value = source.to_owned();
                for field in ["selected_folder", "resolved_folder"] {
                    let from = format!("\"{field}\": {}", &old[..old.len() - 1]);
                    let to = format!("\"{field}\": {}", &new[..new.len() - 1]);
                    value = value.replace(&from, &to);
                }
                raw = value.into_bytes();
            }
        } else if name == "producer-fixture/alias" || name == "producer-fixture/replacement" {
            raw = self.bind(std::str::from_utf8(&raw).unwrap()).into_bytes();
        } else if name.ends_with("/.git")
            || name.ends_with("/gitdir")
            || name.ends_with("/.git/config")
            || name == "forbidden-helper"
        {
            // Git worktree pointer files/config helper selectors are explicit
            // fixture inputs; object/index bytes are never root-rewritten.
            if let Ok(value) = std::str::from_utf8(&raw) {
                raw = value
                    .replace(self.old_root(), self.root_text())
                    .into_bytes();
            }
        }
        raw
    }

    fn setup(&mut self, wanted: &str) {
        let before = self
            .cursor
            .as_ref()
            .map(|key| self.entries(key).clone())
            .unwrap_or_default();
        let after = self.entries(wanted).clone();
        let mut removed: Vec<_> = before
            .keys()
            .filter(|name| !after.contains_key(*name))
            .cloned()
            .collect();
        removed.sort_by_key(|name| std::cmp::Reverse(name.len()));
        for name in removed {
            interrupt_point();
            if name == "." || Self::held_race_path(&name) {
                continue;
            }
            let path = self.path(&name);
            if let Ok(info) = fs::symlink_metadata(&path) {
                if info.is_dir() {
                    fs::remove_dir(&path).unwrap();
                } else {
                    fs::remove_file(&path).unwrap();
                }
            }
        }
        let mut names: Vec<_> = after.keys().cloned().collect();
        names.sort_by_key(|name| (name.split('/').count(), name.clone()));
        for name in names {
            interrupt_point();
            if Self::held_race_path(&name) {
                continue;
            }
            let new = self.node(after[&name].as_str().unwrap()).clone();
            let old = before
                .get(&name)
                .map(|key| self.node(key.as_str().unwrap()));
            let changed = old.is_none_or(|old| {
                ["kind", "mode", "blob", "target", "sha256"]
                    .iter()
                    .any(|key| old[*key] != new[*key])
            });
            if !changed {
                continue;
            }
            let path = self.path(&name);
            match text(&new, "kind") {
                "directory" => {
                    if !path.exists() {
                        fs::create_dir(&path).unwrap();
                    }
                }
                "symlink" => {
                    if fs::symlink_metadata(&path).is_ok() {
                        fs::remove_file(&path).unwrap();
                    }
                    symlink(self.bind(text(&new, "target")), &path).unwrap();
                }
                "compiled-producer" => {
                    fs::copy(&self.producer, &path).unwrap();
                }
                "file" => {
                    fs::write(&path, self.file_bytes(&name, &new)).unwrap();
                }
                other => panic!("unknown fixture node {other}"),
            }
            if new["kind"] != "symlink" {
                fs::set_permissions(
                    path,
                    fs::Permissions::from_mode(new["mode"].as_u64().unwrap() as u32),
                )
                .unwrap();
            }
            if name.ends_with("/state/repository.json") {
                if let Ok(record) = serde_json::from_slice::<J>(self.bytes(text(&new, "blob"))) {
                    if record["registration_id"].is_string() {
                        let reference = format!(
                            "repository-sha256:{}",
                            sha(&[
                                b"coven.repository-registration:v1\0".as_slice(),
                                self.bytes(text(&new, "blob"))
                            ]
                            .concat())
                        );
                        let expected = self.file_bytes(&name, &new);
                        self.revisions.insert(
                            reference,
                            format!(
                                "repository-sha256:{}",
                                sha(
                                    &[b"coven.repository-registration:v1\0".as_slice(), &expected]
                                        .concat()
                                )
                            ),
                        );
                    }
                }
            }
        }
        self.cursor = Some(wanted.to_owned());
    }

    fn git_environment(&self, command: &mut Command) {
        command
            .env_clear()
            .env("PATH", self.git.parent().unwrap())
            .env("HOME", "/dev/null")
            .env("XDG_CONFIG_HOME", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_SYSTEM", "/dev/null")
            .env("LC_ALL", "C")
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_ALLOW_PROTOCOL", "")
            .env("GIT_AUTHOR_NAME", "Fixture")
            .env("GIT_AUTHOR_EMAIL", "fixture@example.invalid")
            .env("GIT_COMMITTER_NAME", "Fixture")
            .env("GIT_COMMITTER_EMAIL", "fixture@example.invalid")
            .env("GIT_AUTHOR_DATE", STAMP)
            .env("GIT_COMMITTER_DATE", STAMP)
            .env("TMPDIR", &self.root);
    }

    fn git_setup(&mut self, call: &J) {
        self.setup(text(call, "before"));
        let cwd = PathBuf::from(self.bind(text(call, "cwd")));
        assert!(cwd.starts_with(&self.root));
        let mut command = Command::new(&self.git);
        command.args([
            "-c",
            "commit.gpgsign=false",
            "-c",
            "core.hooksPath=/dev/null",
        ]);
        for arg in call["argv"].as_array().unwrap() {
            command.arg(self.bind(arg.as_str().unwrap()));
        }
        command.current_dir(&cwd);
        self.git_environment(&mut command);
        let (code, out, err) = Process::start(&mut command, interrupt_point).finish(10);
        assert_eq!(
            code,
            0,
            "{} {}",
            text(call, "id"),
            String::from_utf8_lossy(&err)
        );
        if call["argv"] == json!(["--version"]) {
            let version = std::str::from_utf8(&out).unwrap();
            assert!(
                version.starts_with("git version 2.56."),
                "installed Git 2.56 family required: {version}"
            );
            println!("process fixture Git: {}", version.trim());
        } else {
            let expected = self.bytes(text(call, "stdout"));
            let expected = std::str::from_utf8(expected)
                .unwrap()
                .replace(self.old_root(), self.root_text());
            assert_eq!(
                out,
                expected.as_bytes(),
                "{} real Git setup stdout",
                text(call, "id")
            );
        }
        // Split index names hash kernel-dependent index stat fields. Bind only
        // the generated leaf name; retain live Git's index/shared-index bytes.
        let entries = self.entries(text(call, "after")).clone();
        for name in entries
            .keys()
            .filter(|name| name.rsplit('/').next().unwrap().starts_with("sharedindex."))
        {
            let leaf = name.rsplit('/').next().unwrap();
            if leaf.len() > 20 && !self.path(name).exists() {
                let parent = self.path(name).parent().unwrap().to_owned();
                let candidates: Vec<_> = fs::read_dir(parent)
                    .unwrap()
                    .map(|entry| entry.unwrap().path())
                    .filter(|path| {
                        path.file_name()
                            .unwrap()
                            .to_str()
                            .unwrap()
                            .starts_with("sharedindex.")
                    })
                    .collect();
                assert_eq!(candidates.len(), 1);
                self.path_aliases.insert(
                    name.clone(),
                    candidates[0]
                        .strip_prefix(&self.root)
                        .unwrap()
                        .to_str()
                        .unwrap()
                        .to_owned(),
                );
            }
        }
        self.cursor = Some(text(call, "after").to_owned());
    }

    fn cli(&self, argv: &[String], cwd: &Path, environment: &J) -> Command {
        let mut command = Command::new(&self.binary);
        command.args(argv).current_dir(cwd).env_clear();
        for (key, value) in environment.as_object().unwrap() {
            let value = value.as_str().unwrap();
            let value = if key == "PATH"
                && value
                    == Path::new(text(&self.corpus, "git_executable"))
                        .parent()
                        .unwrap()
                        .to_str()
                        .unwrap()
            {
                self.git.parent().unwrap().to_str().unwrap().to_owned()
            } else {
                self.bind(value)
            };
            command.env(key, value);
        }
        command.env("TMPDIR", &self.root);
        command
    }

    fn bind_paths(&self, value: &mut J, key: &str) {
        match value {
            J::Object(map) => {
                for (key, value) in map {
                    self.bind_paths(value, key);
                }
            }
            J::Array(values) => {
                for value in values {
                    self.bind_paths(value, key);
                }
            }
            J::String(string)
                if [
                    "canonical_root",
                    "git_dir",
                    "common_dir",
                    "path",
                    "selected_path",
                    "resolved_path",
                    "workspace",
                    "folder",
                    "resolved_folder",
                    "argv",
                ]
                .contains(&key) =>
            {
                *string = self.bind(string);
            }
            _ => {}
        }
    }

    fn bind_record(&mut self, reference: &J, actual: &J) -> J {
        let id = text(reference, "registration_id");
        if let Some(bound) = self.records.get(id) {
            return bound.clone();
        }
        let mut bound = reference.clone();
        self.bind_paths(&mut bound, "");
        let ident = text(actual, "registration_id");
        assert_eq!(ident.len(), 36);
        assert_eq!(&ident[14..15], "4");
        assert!(matches!(&ident[19..20], "8" | "9" | "a" | "b"));
        assert!(
            ident
                .bytes()
                .enumerate()
                .all(|(at, c)| if [8, 13, 18, 23].contains(&at) {
                    c == b'-'
                } else {
                    c.is_ascii_digit() || (b'a'..=b'f').contains(&c)
                })
        );
        timestamp(&actual["registered_at"]);
        bound["registration_id"] = actual["registration_id"].clone();
        bound["registered_at"] = actual["registered_at"].clone();
        for (key, field) in [
            ("root", "canonical_root"),
            ("git_dir", "git_dir"),
            ("common_dir", "common_dir"),
        ] {
            let info = fs::metadata(text(&bound, field)).unwrap();
            bound["filesystem"][key] = json!({"device":info.dev(),"inode":info.ino()});
        }
        self.records.insert(id.to_owned(), bound.clone());
        bound
    }

    fn expected_report(&mut self, row: &J, actual: &J, before_identity: &Option<J>) -> J {
        let raw = self.bytes(text(row, "stdout"));
        let mut expected: J = serde_json::from_slice(raw).unwrap();
        self.bind_paths(&mut expected, "");
        if expected["registration"].is_object() {
            let reference = expected["registration"].clone();
            expected["registration"] = self.bind_record(&reference, &actual["registration"]);
            let relative = Path::new(text(row, "cwd"))
                .strip_prefix(self.old_root())
                .unwrap()
                .join("state/repository.json");
            let key = relative.to_str().unwrap();
            let node_key = self.entries(text(row, "after"))[key].as_str().unwrap();
            let original = self.bytes(text(self.node(node_key), "blob"));
            let raw = patch_record(original, &expected["registration"]);
            let revision = format!(
                "repository-sha256:{}",
                sha(&[b"coven.repository-registration:v1\0".as_slice(), &raw].concat())
            );
            self.revisions
                .insert(text(&expected, "revision").to_owned(), revision.clone());
            expected["revision"] = json!(revision);
            assert_eq!(
                fs::read(self.root.join(relative)).unwrap(),
                raw,
                "{} complete independent authority bytes",
                text(row, "id")
            );
        }
        if expected["executable"].is_object() {
            for field in ["identity", "identity_after"] {
                if !expected["executable"][field].is_null() {
                    expected["executable"][field] = before_identity.as_ref().unwrap().clone();
                }
            }
        }
        if row["argv"][0] == "worker" {
            assert_eq!(
                expected["probes"].as_array().unwrap().len(),
                actual["probes"].as_array().unwrap().len()
            );
            for (probe, observed) in expected["probes"]
                .as_array_mut()
                .unwrap()
                .iter_mut()
                .zip(actual["probes"].as_array().unwrap())
            {
                timestamp(&observed["observed_at"]);
                assert!(observed["duration_ms"].as_f64().unwrap() >= 0.0);
                probe["observed_at"] = observed["observed_at"].clone();
                probe["duration_ms"] = observed["duration_ms"].clone();
            }
        }
        if row["argv"][0] == "observe" {
            for field in ["started_at", "observed_at"] {
                timestamp(&actual[field]);
                expected[field] = actual[field].clone();
            }
            assert!(actual["duration_ms"].as_f64().unwrap() >= 0.0);
            expected["duration_ms"] = actual["duration_ms"].clone();
        }
        expected
    }

    fn calls(&self, row: &J) -> usize {
        let path = self.root.join("producer-fixture/calls.jsonl");
        let raw = match fs::read(path) {
            Ok(raw) => raw,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(error) => panic!("producer call log unavailable: {error}"),
        };
        let calls: Vec<J> = raw
            .split(|b| *b == b'\n')
            .filter(|line| !line.is_empty())
            .map(|line| serde_json::from_slice(line).unwrap())
            .collect();
        assert_eq!(
            calls.len(),
            row["calls"].as_array().unwrap().len(),
            "{} actual producer call count",
            text(row, "id")
        );
        for (actual, reference) in calls.iter().zip(row["calls"].as_array().unwrap()) {
            assert_eq!(
                actual
                    .as_object()
                    .unwrap()
                    .keys()
                    .cloned()
                    .collect::<BTreeSet<_>>(),
                ["argv", "cwd", "environment", "stdin_bytes", "fds"]
                    .map(str::to_owned)
                    .into_iter()
                    .collect()
            );
            let mut expected = reference.clone();
            self.bind_paths(&mut expected, "");
            assert_eq!(actual["argv"], expected["argv"]);
            assert_eq!(
                actual["cwd"].as_str().unwrap(),
                self.bind(text(reference, "cwd"))
            );
            assert_eq!(actual["stdin_bytes"], 0);
            let environment: serde_json::Map<String, J> = row["env"]
                .as_object()
                .unwrap()
                .iter()
                .filter(|(key, _)| {
                    ["PATH", "HOME", "SHELL", "LANG", "LC_ALL", "TERM"].contains(&key.as_str())
                })
                .map(|(key, value)| {
                    (
                        key.clone(),
                        json!(if key == "PATH"
                            && value.as_str().unwrap()
                                == Path::new(text(&self.corpus, "git_executable"))
                                    .parent()
                                    .unwrap()
                                    .to_str()
                                    .unwrap()
                        {
                            self.git.parent().unwrap().to_str().unwrap().to_owned()
                        } else {
                            self.bind(value.as_str().unwrap())
                        }),
                    )
                })
                .collect();
            assert_eq!(actual["environment"], J::Object(environment));
            let descriptors = actual["fds"].as_array().unwrap();
            assert!(
                descriptors.iter().all(|value| !value
                    .as_str()
                    .unwrap()
                    .contains(".workspace.lock")
                    && !value.as_str().unwrap().contains("repository.json"))
            );
            #[cfg(target_os = "linux")]
            assert_eq!(descriptors.len(), 3);
        }
        calls.len()
    }

    fn check(&mut self, row: &J) {
        self.setup(text(row, "before"));
        let log = self.root.join("producer-fixture/calls.jsonl");
        if log.exists() {
            fs::remove_file(&log).unwrap();
        }
        let argv: Vec<String> = row["argv"]
            .as_array()
            .unwrap()
            .iter()
            .map(|arg| self.bind(arg.as_str().unwrap()))
            .collect();
        let cwd = PathBuf::from(self.bind(text(row, "cwd")));
        let selected = if argv[0] == "worker" || argv[0] == "observe" {
            argv.iter()
                .position(|arg| arg == "--executable")
                .map(|at| PathBuf::from(&argv[at + 1]))
                .or_else(|| {
                    (text(row, "category") == "default_executable")
                        .then(|| self.root.join("producer-fixture/djinn"))
                })
        } else {
            None
        };
        let selected = selected
            .filter(|path| path.starts_with(&self.root))
            .and_then(|path| path.canonicalize().ok());
        if let Some(path) = &selected {
            assert!(path.starts_with(&self.root));
        }
        let before_identity = selected.as_ref().map(|path| identity(path));
        let held = row["known_lock"]
            .as_bool()
            .unwrap()
            .then(|| Lock::hold(&cwd.join("state/.workspace.lock")));
        let before = tree(&self.root);
        let mut command = self.cli(&argv, &cwd, &row["env"]);
        self.cli_calls += 1;
        let (code, out, err) = Process::start(&mut command, interrupt_point).finish(48);
        assert_eq!(
            code,
            row["code"].as_i64().unwrap() as i32,
            "{} {}\n{}",
            text(row, "id"),
            text(row, "category"),
            String::from_utf8_lossy(&err)
        );
        assert!(
            !out.windows(SECRET.len()).any(|part| part == SECRET)
                && !err.windows(SECRET.len()).any(|part| part == SECRET)
        );
        let after = tree(&self.root);
        let workspace = cwd.strip_prefix(&self.root).unwrap().to_str().unwrap();
        let mutation = row["mutation"].as_bool().unwrap();
        let init = text(row, "category") == "native_init";
        let alias = text(row, "category") == "fingerprint_precedence";
        let allowed = |name: &str| {
            name == "producer-fixture/calls.jsonl" && !row["calls"].as_array().unwrap().is_empty()
                || alias && name == "producer-fixture/selected-alias"
                || init
                    && (name == "cli-created-workspace"
                        || name.starts_with("cli-created-workspace/"))
                || mutation
                    && (name == format!("{workspace}/state/repository.json")
                        || name == format!("{workspace}/state/.workspace.lock"))
                    && !before.contains_key(name)
        };
        for (name, node) in &before {
            if !allowed(name) {
                assert_eq!(
                    after.get(name),
                    Some(node),
                    "{} changed existing {name}",
                    text(row, "id")
                );
            }
        }
        for name in after.keys() {
            assert!(
                before.contains_key(name) || allowed(name),
                "{} unexpected effect {name}",
                text(row, "id")
            );
        }
        if alias {
            assert_eq!(
                fs::read_link(self.root.join("producer-fixture/selected-alias")).unwrap(),
                self.root.join("producer-fixture/replacement-producer")
            );
        }
        if let Some(path) = selected {
            assert_eq!(
                identity(&path),
                before_identity.clone().unwrap(),
                "producer bytes/identity changed"
            );
        }
        let calls = self.calls(row);
        self.producer_calls += calls;
        if init {
            assert!(cwd.join("cli-created-workspace").is_dir() && err.is_empty());
        } else if text(row, "category") == "help" {
            assert!(!out.is_empty() && err.is_empty());
            for flag in
                ["--help", "--json"]
                    .into_iter()
                    .chain(match (argv[0].as_str(), argv[1].as_str()) {
                        ("repository", "inspect") => vec!["--verify"],
                        ("repository", "register") => vec![
                            "--path",
                            "--base",
                            "--delivery-target",
                            "--expect-repository-revision",
                        ],
                        ("worker", _) => vec![
                            "--adapter",
                            "--profile",
                            "--executable",
                            "--timeout",
                            "--max-output-bytes",
                        ],
                        _ => vec![
                            "--executable",
                            "--folder",
                            "--timeout",
                            "--max-output-bytes",
                        ],
                    })
            {
                assert!(out.windows(flag.len()).any(|part| part == flag.as_bytes()));
            }
        } else if self.bytes(text(row, "stdout")).first() == Some(&b'{') {
            let actual: J = serde_json::from_slice(&out).unwrap();
            let expected = self.expected_report(row, &actual, &before_identity);
            assert_eq!(
                actual,
                expected,
                "{} complete observer/repository report",
                text(row, "id")
            );
            assert!(err.is_empty());
            if argv[0] == "repository" || argv[0] == "observe" {
                assert!(out.is_ascii());
            }
            if argv[0] == "worker" && workspace.contains('\u{96ea}') {
                assert!(out.windows(3).any(|part| part == "\u{96ea}".as_bytes()));
            }
        } else if !self.bytes(text(row, "stdout")).is_empty() {
            let original = std::str::from_utf8(self.bytes(text(row, "stdout"))).unwrap();
            let mut expected = original.replace(self.old_root(), self.root_text());
            if let Some(identity) = before_identity {
                let prefix = "Executable SHA256: ";
                if let Some(at) = expected.find(prefix) {
                    let start = at + prefix.len();
                    assert_eq!(expected[start..].find('\n'), Some(64));
                    expected.replace_range(start..start + 64, text(&identity, "sha256"));
                }
            }
            assert_eq!(
                out,
                expected.as_bytes(),
                "{} full human renderer",
                text(row, "id")
            );
            assert!(err.is_empty());
            assert!(!out.contains(&0x1b));
            if let Some(at) = argv.iter().position(|arg| arg == "--executable") {
                if argv[at + 1].contains('\n') {
                    assert!(
                        !out.windows(argv[at + 1].len())
                            .any(|part| part == argv[at + 1].as_bytes())
                    );
                }
            }
        } else {
            assert!(out.is_empty() && !err.is_empty());
        }
        if mutation {
            assert_eq!(
                fs::metadata(cwd.join("state/repository.json"))
                    .unwrap()
                    .mode()
                    & 0o777,
                0o600
            );
        }
        drop(held);
        if row["counted"].as_bool().unwrap() {
            *self
                .counts
                .entry(text(row, "category").to_owned())
                .or_default() += 1;
        }
        self.cursor = Some(text(row, "after").to_owned());
    }
}

impl Suite {
    fn race_workspace(&self, name: &str) -> PathBuf {
        let workspace = self.root.join(name);
        fs::create_dir(&workspace).unwrap();
        fs::create_dir(workspace.join("state")).unwrap();
        for (name, raw) in [
            ("coven.json", b"corrupt\xff".as_slice()),
            ("coven.toml", b"[broken"),
            ("state/tasks.json", b"null"),
            ("state/agents.json", b"[]"),
            ("state/execution.json", b"authority-sentinel"),
        ] {
            fs::write(workspace.join(name), raw).unwrap();
        }
        let lock = workspace.join("state/.workspace.lock");
        File::create(&lock).unwrap();
        fs::set_permissions(lock, fs::Permissions::from_mode(0o600)).unwrap();
        workspace
    }

    fn race_args(&self, workspace: &Path, target: &str) -> Vec<String> {
        let prototype = self.corpus["rows"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| text(row, "category") == "initialized_registration")
            .unwrap();
        let report: J = serde_json::from_slice(self.bytes(text(prototype, "stdout"))).unwrap();
        vec![
            "repository".into(),
            "register".into(),
            workspace.to_str().unwrap().into(),
            "--path".into(),
            self.root.join("race-checkout").to_str().unwrap().into(),
            "--base".into(),
            text(&report["registration"], "base_commit").into(),
            "--delivery-target".into(),
            target.into(),
            "--expect-repository-revision".into(),
            "repository-unregistered:v1".into(),
            "--json".into(),
        ]
    }

    fn race_environment(&self, git: bool) -> J {
        json!({"PATH":if git {self.git.parent().unwrap().to_str().unwrap().to_owned()} else {String::new()},
            "HOME":self.root.join("home"),"SHELL":"/bin/sh","LANG":"C.UTF-8","LC_ALL":"C.UTF-8","TERM":"dumb",
            "PYTHONDONTWRITEBYTECODE":"1","COVEN_MULTIPLEXER":"","DJINN_HOME":"/must-not-inherit",
            "OPENAI_API_KEY":"PRIVATE_NATIVE_TRANSCRIPT","GIT_CONFIG_COUNT":"1","GIT_CONFIG_KEY_0":"core.fsmonitor","GIT_CONFIG_VALUE_0":"/must-not-run"})
    }

    fn race_expected(
        &mut self,
        workspace: &Path,
        target: &str,
        actual: &J,
        replayed: bool,
        uncertain: bool,
    ) -> J {
        let prototype = self.corpus["rows"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| text(row, "category") == "initialized_registration")
            .unwrap()
            .clone();
        let mut expected: J =
            serde_json::from_slice(self.bytes(text(&prototype, "stdout"))).unwrap();
        let before_registration = expected["registration"].clone();
        let mut reference = before_registration.clone();
        let repository = self.root.join("race-checkout");
        reference["canonical_root"] = json!(repository);
        reference["git_dir"] = json!(repository.join(".git"));
        reference["common_dir"] = json!(repository.join(".git"));
        reference["original_request"]["path"] = json!(repository);
        reference["original_request"]["delivery_target"] = json!(target);
        reference["delivery_target"] = json!(target);
        // Each race uses a fresh metadata binding. Winner selection itself stays
        // nondeterministic and must be one of the two independently supplied refs.
        let id = text(&reference, "registration_id").to_owned();
        self.records.remove(&id);
        let bound = self.bind_record(&reference, &actual["registration"]);
        let tree = self.entries(text(&prototype, "after"));
        let name = Path::new(text(&prototype, "cwd"))
            .strip_prefix(self.old_root())
            .unwrap()
            .join("state/repository.json");
        let node = self.node(tree[name.to_str().unwrap()].as_str().unwrap());
        let raw = patch_record(self.bytes(text(node, "blob")), &bound);
        assert_eq!(
            fs::read(workspace.join("state/repository.json")).unwrap(),
            raw,
            "race authority exact independent protocol bytes"
        );
        assert_eq!(
            fs::metadata(workspace.join("state/repository.json"))
                .unwrap()
                .mode()
                & 0o777,
            0o600
        );
        expected["registration"] = bound;
        expected["revision"] = json!(format!(
            "repository-sha256:{}",
            sha(&[b"coven.repository-registration:v1\0".as_slice(), &raw].concat())
        ));
        expected["replayed"] = json!(replayed);
        if replayed {
            expected["observations"] = json!({"status":"not_assessed"});
        }
        expected["delivery"] =
            json!({"outcome":if uncertain {"durability_uncertain"} else {"durably_committed"}});
        expected
    }

    fn races(&mut self) {
        assert!(!self.races_done);
        self.races_done = true;
        let repository_before = tree(&self.root.join("race-checkout"));
        for (category, reverse) in [
            ("same_flock_cas_native", false),
            ("same_flock_cas_python", true),
        ] {
            for identical in [true, false] {
                let name = format!(
                    "race-{}{}",
                    if reverse { "python" } else { "native" },
                    if identical { "True" } else { "False" }
                );
                let workspace = self.race_workspace(&name);
                let lock = workspace.join("state/.workspace.lock");
                let inode = fs::metadata(&lock).unwrap().ino();
                let before = tree(&workspace);
                let held = Lock::hold(&lock);
                let targets = if identical {
                    vec!["refs/heads/one", "refs/heads/one"]
                } else if reverse {
                    vec!["refs/heads/two", "refs/heads/one"]
                } else {
                    vec!["refs/heads/one", "refs/heads/two"]
                };
                let mut children = Vec::new();
                for target in &targets {
                    let args = self.race_args(&workspace, target);
                    let mut command = self.cli(&args, &workspace, &self.race_environment(true));
                    self.cli_calls += 1;
                    children.push(Process::start(&mut command, interrupt_point));
                }
                std::thread::sleep(Duration::from_millis(400));
                interrupt_point();
                assert!(
                    children
                        .iter_mut()
                        .all(|child| child.child.try_wait().unwrap().is_none())
                );
                assert!(!workspace.join("state/repository.json").exists());
                assert_eq!(tree(&workspace), before);
                assert_eq!(fs::metadata(&lock).unwrap().ino(), inode);
                drop(held);
                let responses: Vec<_> = children.iter_mut().map(|child| child.finish(45)).collect();
                let mut codes: Vec<_> = responses.iter().map(|response| response.0).collect();
                codes.sort();
                assert_eq!(codes, if identical { vec![0, 0] } else { vec![0, 1] });
                let winners: Vec<J> = responses
                    .iter()
                    .filter(|result| result.0 == 0)
                    .map(|(_, out, err)| {
                        assert!(err.is_empty());
                        serde_json::from_slice(out).unwrap()
                    })
                    .collect();
                let first = winners
                    .iter()
                    .find(|value| value["replayed"] == false)
                    .unwrap();
                let target = text(
                    &first["registration"]["original_request"],
                    "delivery_target",
                )
                .to_owned();
                assert!(targets.contains(&target.as_str()));
                let mut replayed = Vec::new();
                for winner in &winners {
                    let replay = winner["replayed"].as_bool().unwrap();
                    replayed.push(replay);
                    let expected = self.race_expected(&workspace, &target, winner, replay, false);
                    assert_eq!(winner, &expected);
                    assert_eq!(winner["revision"], first["revision"]);
                }
                if identical {
                    replayed.sort();
                    assert_eq!(replayed, vec![false, true]);
                }
                for (_, out, err) in responses {
                    assert!(
                        !out.windows(SECRET.len()).any(|v| v == SECRET)
                            && !err.windows(SECRET.len()).any(|v| v == SECRET)
                    );
                }
                let after = tree(&workspace);
                for (name, node) in &before {
                    assert_eq!(after.get(name), Some(node));
                }
                assert_eq!(
                    after
                        .keys()
                        .filter(|name| !before.contains_key(*name))
                        .cloned()
                        .collect::<Vec<_>>(),
                    vec!["state/repository.json"]
                );
                assert_eq!(fs::metadata(&lock).unwrap().ino(), inode);
                let reacquired = Lock::hold(&lock);
                drop(reacquired);
                assert_eq!(tree(&self.root.join("race-checkout")), repository_before);
                *self.counts.entry(category.into()).or_default() += 1;
            }
        }
        // Independent OS-first blocked-process death, then native-first known
        // result confirmation under the same persistent OS-held lock inode.
        let workspace = self.race_workspace("race-native-death");
        let lock = workspace.join("state/.workspace.lock");
        let inode = fs::metadata(&lock).unwrap().ino();
        let before = tree(&workspace);
        let held = Lock::hold(&lock);
        let target = "refs/heads/after-death";
        let args = self.race_args(&workspace, target);
        let mut command = self.cli(&args, &workspace, &self.race_environment(true));
        self.cli_calls += 1;
        let mut child = Process::start(&mut command, interrupt_point);
        std::thread::sleep(Duration::from_millis(400));
        interrupt_point();
        assert!(child.child.try_wait().unwrap().is_none());
        assert!(!workspace.join("state/repository.json").exists());
        assert_eq!(
            unsafe { libc::kill(child.child.id() as libc::pid_t, libc::SIGKILL) },
            0
        );
        let (code, out, err) = child.finish(5);
        assert_eq!(code, -1);
        assert!(out.is_empty() && err.is_empty());
        assert_eq!(tree(&workspace), before);
        drop(held);
        let mut command = self.cli(&args, &workspace, &self.race_environment(true));
        self.cli_calls += 1;
        let (code, out, err) = Process::start(&mut command, interrupt_point).finish(45);
        assert_eq!(code, 0);
        assert!(err.is_empty());
        let actual: J = serde_json::from_slice(&out).unwrap();
        let expected = self.race_expected(&workspace, target, &actual, false, false);
        assert_eq!(actual, expected);
        let committed = tree(&workspace);
        let held = Lock::hold(&lock);
        let mut command = self.cli(&args, &workspace, &self.race_environment(false));
        self.cli_calls += 1;
        let (code, out, err) = Process::start(&mut command, interrupt_point).finish(10);
        assert_eq!(code, 2);
        assert!(err.is_empty());
        let actual: J = serde_json::from_slice(&out).unwrap();
        let expected = self.race_expected(&workspace, target, &actual, true, true);
        assert_eq!(actual, expected);
        assert_eq!(tree(&workspace), committed);
        drop(held);
        let mut command = self.cli(&args, &workspace, &self.race_environment(false));
        self.cli_calls += 1;
        let (code, out, err) = Process::start(&mut command, interrupt_point).finish(10);
        assert_eq!(code, 0);
        assert!(err.is_empty());
        let actual: J = serde_json::from_slice(&out).unwrap();
        let expected = self.race_expected(&workspace, target, &actual, true, false);
        assert_eq!(actual, expected);
        assert_eq!(tree(&workspace), committed);
        assert_eq!(fs::metadata(&lock).unwrap().ino(), inode);
        assert_eq!(tree(&self.root.join("race-checkout")), repository_before);
        self.native_guards += 1;
    }
}

pub fn run(binary: &Path) {
    assert_eq!(sha(PROOF), PROOF_SHA);
    let proof: J = serde_json::from_slice(PROOF).unwrap();
    assert_eq!(proof["schema_version"], 1);
    assert_eq!(proof["historical_commit"], PIN);
    assert_eq!(text(&proof, "corpus_sha256"), sha(CORPUS));
    let corpus: J = serde_json::from_slice(CORPUS).unwrap();
    assert_eq!(corpus["historical_commit"], PIN);
    assert_eq!(corpus["source_sha256"], proof["source_sha256"]);
    assert_eq!(
        corpus["source_sha256"]
            .as_object()
            .unwrap()
            .keys()
            .filter(|name| name.starts_with("runner/"))
            .count(),
        25
    );
    let rows = corpus["rows"].as_array().unwrap().clone();
    let git_calls = corpus["git_calls"].as_array().unwrap().clone();
    assert_eq!(rows.len(), 141);
    assert_eq!(git_calls.len(), 37);
    assert_eq!(proof["rows"], 141);
    assert_eq!(proof["git_setup_calls"], 37);
    let mut blobs = BTreeMap::new();
    for (key, blob) in corpus["blobs"].as_object().unwrap() {
        let mut raw = STANDARD.decode(text(blob, "base64")).unwrap();
        let spaces = blob["spaces"].as_u64().unwrap() as usize;
        assert!(spaces <= 65537);
        raw.resize(raw.len() + spaces, b' ');
        assert_eq!(raw.len(), blob["length"].as_u64().unwrap() as usize);
        assert_eq!(sha(&raw), *key);
        blobs.insert(key.clone(), raw);
    }
    for section in ["nodes", "trees"] {
        for (key, value) in corpus[section].as_object().unwrap() {
            assert_eq!(sha(&encoded(value)), *key);
        }
    }
    for (index, row) in rows.iter().enumerate() {
        let id = format!("process-{:03}", index + 1);
        assert_eq!(text(row, "id"), id);
        assert_eq!(proof["row_ids"][index], id);
        assert_eq!(row["scenario"], proof["scenario_ids"][index]);
        assert_eq!(sha(&encoded(row)), text(&proof["row_sha256"], &id));
        assert_eq!(row["counted"], text(row, "category") != "native_init");
    }
    let native_counts: BTreeMap<String, usize> =
        serde_json::from_value(proof["native_counts"].clone()).unwrap();
    assert_eq!(native_counts, original_counts());
    assert_eq!(native_counts.values().sum::<usize>(), 144);
    let _signals = Signals::install();
    let run = Run::new();
    #[cfg(target_os = "linux")]
    child_io::descendant_pipe_regression(
        "integration_observation_process::child_io::descendant_pipe_entry",
        run.path(),
        interrupt_point,
    );
    let root = run.path().join("process-root");
    fs::create_dir(&root).unwrap();
    let git = locate("git");
    let rustc = installed_rustc(run.path());
    let source = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/support/process_integrations_producer.rs");
    assert_eq!(
        sha(&fs::read(&source).unwrap()),
        text(
            &corpus["source_sha256"],
            "tests/support/process_integrations_producer.rs"
        )
    );
    let producer = run.path().join("compiled-producer");
    let mut command = Command::new(&rustc);
    command.arg("--version").env("TMPDIR", run.path());
    let (code, out, err) = Process::start(&mut command, interrupt_point).finish(10);
    assert_eq!(code, 0);
    assert!(err.is_empty());
    let version = std::str::from_utf8(&out).unwrap();
    assert!(version.starts_with("rustc "));
    println!(
        "process fixture compiler: {} ({})",
        version.trim(),
        rustc.display()
    );
    let mut command = Command::new(&rustc);
    command
        .arg("--edition=2021")
        .arg(&source)
        .arg("-o")
        .arg(&producer)
        .env("TMPDIR", run.path());
    let (code, _, err) = Process::start(&mut command, interrupt_point).finish(60);
    assert_eq!(
        code,
        0,
        "inert producer compile: {}",
        String::from_utf8_lossy(&err)
    );
    let mut suite = Suite {
        corpus,
        blobs,
        root,
        binary: binary.to_owned(),
        git,
        producer,
        cursor: None,
        records: BTreeMap::new(),
        revisions: BTreeMap::new(),
        path_aliases: BTreeMap::new(),
        counts: BTreeMap::new(),
        races_done: false,
        native_guards: 0,
        cli_calls: 0,
        producer_calls: 0,
    };
    let mut setup = 0;
    for (index, row) in rows.iter().enumerate() {
        while setup < git_calls.len()
            && git_calls[setup]["at_row"].as_u64().unwrap() as usize == index
        {
            let call = &git_calls[setup];
            assert_eq!(text(call, "id"), format!("git-{:03}", setup + 1));
            suite.git_setup(call);
            if text(call, "cwd").ends_with("/race-checkout")
                && call["argv"] == json!(["rev-parse", "HEAD"])
            {
                suite.races();
            }
            setup += 1;
        }
        suite.check(row);
    }
    assert_eq!(setup, 37);
    assert!(suite.races_done);
    assert_eq!(suite.counts, native_counts);
    assert_eq!(suite.native_guards, 1);
    assert_eq!(suite.cli_calls, 153);
    let producer_calls: usize = rows
        .iter()
        .map(|row| row["calls"].as_array().unwrap().len())
        .sum();
    assert_eq!(producer_calls, 99);
    assert_eq!(suite.producer_calls, producer_calls);
    println!(
        "native process integration: 144 original counted scenarios, 141 deterministic CLI rows, four live race cases, one native death/reacquisition guard; {} actual CLI starts, {} actual controlled producer calls, 37 real Git setup commands",
        suite.cli_calls, suite.producer_calls
    );
    drop(suite);
    drop(run);
}
