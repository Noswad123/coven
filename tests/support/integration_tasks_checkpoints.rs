//! Full historical workspace/guidance matrices, executed only by the native CLI.
//! Protocol inputs and reference streams remain opaque bytes (including bigints).
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::{CString, OsString},
    fs::{self, File},
    io::Read,
    os::unix::{
        ffi::{OsStrExt, OsStringExt},
        fs::{MetadataExt, PermissionsExt, symlink},
        process::CommandExt,
    },
    path::{Component, Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

const CORPUS: &[u8] = include_bytes!("../retirement/fixtures/integration_tasks_checkpoints.json");
const PROOF: &[u8] =
    include_bytes!("../retirement/fixtures/integration_tasks_checkpoints_provenance.json");
const PROOF_SHA: &str = "78a1558d59759743d09ed940065766b4d23e11a087fc33283cf6efbbcd77a5c5";
const PIN: &str = "a6ab8bfa27a069e21bb6126c1a40f453b5dae252";

fn sha(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}
fn text(v: &Value) -> &str {
    v.as_str().unwrap()
}
fn decode(v: &Value) -> Vec<u8> {
    let bytes = STANDARD.decode(text(v)).unwrap();
    assert_eq!(STANDARD.encode(&bytes), text(v));
    bytes
}
fn encoded(v: &Value) -> Vec<u8> {
    // Captured manifests contain only ASCII/base64 plus scenario names. Python
    // ensure_ascii escapes every non-ASCII scalar, including supplementary pairs.
    let raw = serde_json::to_string(v).unwrap();
    let mut out = String::new();
    for c in raw.chars() {
        if c.is_ascii() {
            out.push(c);
        } else {
            for unit in c.encode_utf16(&mut [0; 2]) {
                out.push_str(&format!("\\u{unit:04x}"));
            }
        }
    }
    out.push('\n');
    out.into_bytes()
}
fn replace(raw: &[u8], old: &[u8], new: &[u8]) -> Vec<u8> {
    assert!(!old.is_empty());
    let mut out = Vec::new();
    let mut at = 0;
    while at < raw.len() {
        if raw[at..].starts_with(old) {
            out.extend_from_slice(new);
            at += old.len();
        } else {
            out.push(raw[at]);
            at += 1;
        }
    }
    out
}
fn relative(raw: Vec<u8>) -> PathBuf {
    let path = PathBuf::from(OsString::from_vec(raw));
    assert!(
        path.components()
            .all(|p| matches!(p, Component::Normal(_) | Component::CurDir))
    );
    path
}
fn relocate(raw: &[u8], captured: &str, root: &Path) -> Vec<u8> {
    replace(raw, captured.as_bytes(), root.as_os_str().as_bytes())
}

#[derive(Debug, PartialEq, Eq)]
struct Node {
    mode: u32,
    device: u64,
    inode: u64,
    rdev: u64,
    nlink: u64,
    uid: u32,
    gid: u32,
    mtime: (i64, i64),
    kind: &'static str,
    data: Vec<u8>,
}

fn snapshot(root: &Path) -> BTreeMap<Vec<u8>, Node> {
    fn visit(root: &Path, path: &Path, nodes: &mut BTreeMap<Vec<u8>, Node>) {
        let m = fs::symlink_metadata(path).unwrap();
        let (kind, data) = if m.file_type().is_symlink() {
            (
                "symlink",
                fs::read_link(path).unwrap().into_os_string().into_vec(),
            )
        } else if m.is_dir() {
            ("directory", Vec::new())
        } else if m.is_file() {
            let mut input = File::open(path).unwrap();
            let mut hash = Sha256::new();
            let mut buffer = [0; 65536];
            loop {
                let n = input.read(&mut buffer).unwrap();
                if n == 0 {
                    break;
                }
                hash.update(&buffer[..n]);
            }
            let mut bytes = m.len().to_be_bytes().to_vec();
            bytes.extend_from_slice(&hash.finalize());
            ("file", bytes)
        } else {
            assert_eq!(m.mode() & libc::S_IFMT, libc::S_IFIFO);
            ("fifo", Vec::new())
        };
        let key = if path == root {
            b".".to_vec()
        } else {
            path.strip_prefix(root)
                .unwrap()
                .as_os_str()
                .as_bytes()
                .to_vec()
        };
        assert!(
            nodes
                .insert(
                    key,
                    Node {
                        mode: m.mode() & 0o7777,
                        device: m.dev(),
                        inode: m.ino(),
                        rdev: m.rdev(),
                        nlink: m.nlink(),
                        uid: m.uid(),
                        gid: m.gid(),
                        mtime: (m.mtime(), m.mtime_nsec()),
                        kind,
                        data
                    }
                )
                .is_none()
        );
        if kind == "directory" {
            for child in fs::read_dir(path).unwrap() {
                visit(root, &child.unwrap().path(), nodes);
            }
        }
    }
    let mut nodes = BTreeMap::new();
    visit(root, root, &mut nodes);
    nodes
}

struct Run(Option<tempfile::TempDir>);
impl Run {
    fn new() -> Self {
        let cache = std::env::var_os("XDG_CACHE_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").unwrap()).join(".cache"))
            .join("agent-test-runs")
            .canonicalize()
            .unwrap();
        assert!(!cache.starts_with("/tmp") && !cache.starts_with("/dev/shm"));
        let path = CString::new(cache.as_os_str().as_bytes()).unwrap();
        let mut info = std::mem::MaybeUninit::<libc::statfs>::uninit();
        assert_eq!(unsafe { libc::statfs(path.as_ptr(), info.as_mut_ptr()) }, 0);
        let info = unsafe { info.assume_init() };
        assert_ne!(info.f_type, libc::TMPFS_MAGIC);
        assert_ne!(info.f_type as u32, 0x8584_58f6);
        assert!(u128::from(info.f_bavail) * info.f_bsize as u128 > 256 * 1024 * 1024);
        Self(Some(
            tempfile::Builder::new()
                .prefix("integration-tasks-checkpoints-")
                .tempdir_in(cache)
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
            if let Err(error) = run.close() {
                eprintln!("checkpoint fixture cleanup failed: {error}");
                if !std::thread::panicking() {
                    panic!("checkpoint fixture cleanup failed");
                }
            }
        }
    }
}
struct DeniedParent {
    path: PathBuf,
    mode: u32,
}
impl Drop for DeniedParent {
    fn drop(&mut self) {
        fs::set_permissions(&self.path, fs::Permissions::from_mode(self.mode))
            .expect("restore checkpoint permission fixture before cleanup");
    }
}
struct Child(std::process::Child);
impl Drop for Child {
    fn drop(&mut self) {
        // A reaped leader does not prove that its process group or inherited
        // pipe writers are gone. Retain group cleanup through output draining.
        if unsafe { libc::kill(-(self.0.id() as libc::pid_t), libc::SIGKILL) } != 0 {
            let error = std::io::Error::last_os_error();
            if error.raw_os_error() != Some(libc::ESRCH) {
                eprintln!("kill checkpoint CLI process group: {error}");
            }
        }
        self.0.wait().expect("reap checkpoint CLI child");
    }
}

fn readonly_filter() -> Vec<libc::sock_filter> {
    fn instruction(code: u32, jt: u8, jf: u8, k: u32) -> libc::sock_filter {
        libc::sock_filter {
            code: code as u16,
            jt,
            jf,
            k,
        }
    }
    let load = libc::BPF_LD | libc::BPF_W | libc::BPF_ABS;
    let equal = libc::BPF_JMP | libc::BPF_JEQ | libc::BPF_K;
    let ret = libc::BPF_RET | libc::BPF_K;
    let mut filter = vec![instruction(load, 0, 0, 0)]; // seccomp_data.nr
    for call in [
        libc::SYS_flock,
        libc::SYS_socket,
        libc::SYS_connect,
        libc::SYS_clone,
        libc::SYS_clone3,
        libc::SYS_openat2,
        libc::SYS_fsync,
        libc::SYS_fdatasync,
        libc::SYS_mkdirat,
        libc::SYS_unlinkat,
        libc::SYS_renameat,
        libc::SYS_renameat2,
        libc::SYS_fchmod,
        libc::SYS_fchmodat,
        libc::SYS_truncate,
        libc::SYS_ftruncate,
        libc::SYS_linkat,
        libc::SYS_symlinkat,
        libc::SYS_mknodat,
        libc::SYS_mount,
    ] {
        filter.push(instruction(equal, 0, 1, call as u32));
        filter.push(instruction(ret, 0, 0, libc::SECCOMP_RET_KILL_PROCESS));
    }
    #[cfg(target_arch = "x86_64")]
    for call in [
        libc::SYS_mkdir,
        libc::SYS_unlink,
        libc::SYS_rename,
        libc::SYS_chmod,
        libc::SYS_link,
        libc::SYS_symlink,
        libc::SYS_mknod,
        libc::SYS_creat,
        libc::SYS_fork,
        libc::SYS_vfork,
    ] {
        filter.push(instruction(equal, 0, 1, call as u32));
        filter.push(instruction(ret, 0, 0, libc::SECCOMP_RET_KILL_PROCESS));
    }
    // Read-only opens are allowed. Any attempt to create, truncate, or obtain a
    // writable descriptor kills the CLI rather than supplying a caught errno.
    let mut opens = vec![(libc::SYS_openat, 32)]; // args[2]
    #[cfg(target_arch = "x86_64")]
    opens.push((libc::SYS_open, 24)); // args[1]
    for (call, flags) in opens {
        filter.push(instruction(equal, 0, 4, call as u32));
        filter.push(instruction(load, 0, 0, flags));
        filter.push(instruction(
            libc::BPF_JMP | libc::BPF_JSET | libc::BPF_K,
            0,
            1,
            (libc::O_WRONLY | libc::O_RDWR | libc::O_CREAT | libc::O_TRUNC | libc::O_APPEND) as u32,
        ));
        filter.push(instruction(ret, 0, 0, libc::SECCOMP_RET_KILL_PROCESS));
        filter.push(instruction(load, 0, 0, 0));
    }
    filter.push(instruction(equal, 0, 12, libc::SYS_fcntl as u32));
    filter.push(instruction(load, 0, 0, 24));
    for op in [
        libc::F_SETLK,
        libc::F_SETLKW,
        libc::F_OFD_SETLK,
        libc::F_OFD_SETLKW,
        libc::F_GETLK,
    ] {
        filter.push(instruction(equal, 0, 1, op as u32));
        filter.push(instruction(ret, 0, 0, libc::SECCOMP_RET_KILL_PROCESS));
    }
    filter.push(instruction(load, 0, 0, 0));
    filter.push(instruction(ret, 0, 0, libc::SECCOMP_RET_ALLOW));
    filter
}

// Bind only typed historical action-location triples. The original inode, not
// the root spelling, selects the physical directory (including mismatch cases).
fn bind_locations(value: &mut Value, entries: &[Value], root: &Path, captured: &str) {
    match value {
        Value::Object(object) => {
            if object.len() == 3
                && object.contains_key("root")
                && object.contains_key("device")
                && object.contains_key("inode")
            {
                assert!(
                    object["root"].is_string()
                        && object["device"].is_u64()
                        && object["inode"].is_u64()
                );
                let device = object["device"].to_string();
                let inode = object["inode"].to_string();
                let entry = entries
                    .iter()
                    .find(|entry| {
                        entry["kind"] == "directory"
                            && text(&entry["device"]) == device
                            && text(&entry["inode"]) == inode
                    })
                    .unwrap();
                let path = root.join(relative(decode(&entry["path"])));
                let m = fs::metadata(path).unwrap();
                let spelling = text(&object["root"]).to_owned();
                assert!(spelling.starts_with(captured));
                object.insert(
                    "root".into(),
                    String::from_utf8(relocate(spelling.as_bytes(), captured, root))
                        .unwrap()
                        .into(),
                );
                object.insert("device".into(), m.dev().into());
                object.insert("inode".into(), m.ino().into());
            } else {
                for child in object.values_mut() {
                    bind_locations(child, entries, root, captured);
                }
            }
        }
        Value::Array(items) => {
            for child in items {
                bind_locations(child, entries, root, captured);
            }
        }
        _ => {}
    }
}

fn install(
    root: &Path,
    entries: &[Value],
    blobs: &BTreeMap<String, Vec<u8>>,
    captured: &str,
) -> BTreeMap<String, String> {
    if root.exists() {
        fs::remove_dir_all(root).unwrap();
    }
    fs::create_dir(root).unwrap();
    let mut paths = BTreeSet::new();
    for entry in entries {
        let raw = decode(&entry["path"]);
        assert!(paths.insert(raw.clone()));
        let path = root.join(relative(raw.clone()));
        if raw != b"." {
            assert!(
                fs::symlink_metadata(path.parent().unwrap())
                    .unwrap()
                    .is_dir()
            );
        }
        let mode = entry["mode"].as_u64().unwrap() as u32;
        match text(&entry["kind"]) {
            "directory" => {
                if raw != b"." {
                    fs::create_dir(&path).unwrap();
                }
            }
            "file" => fs::write(&path, &blobs[text(&entry["blob"])]).unwrap(),
            "symlink" => symlink(
                OsString::from_vec(relocate(&decode(&entry["target"]), captured, root)),
                &path,
            )
            .unwrap(),
            "fifo" => {
                let c = CString::new(path.as_os_str().as_bytes()).unwrap();
                assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), mode) }, 0);
            }
            kind => panic!("unknown checkpoint fixture kind {kind}"),
        }
        if entry["kind"] != "symlink" {
            fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
        }
    }
    let installed = snapshot(root);
    assert_eq!(installed.keys().cloned().collect::<BTreeSet<_>>(), paths);
    for entry in entries {
        let node = &installed[&decode(&entry["path"])];
        assert_eq!(node.mode as u64, entry["mode"].as_u64().unwrap());
        assert_eq!(node.kind, text(&entry["kind"]));
        if node.kind == "file" {
            let raw = &blobs[text(&entry["blob"])];
            let mut expected = (raw.len() as u64).to_be_bytes().to_vec();
            expected.extend_from_slice(&Sha256::digest(raw));
            assert_eq!(node.data, expected);
        } else if node.kind == "symlink" {
            assert_eq!(
                node.data,
                relocate(&decode(&entry["target"]), captured, root)
            );
        }
    }
    let mut digests = BTreeMap::new();
    // Independently recompute the original protocol SHA-256, never production's
    // encoder or a digest obtained from current native output.
    for suffix in [".json", "runtime-launch-control.json"] {
        for entry in entries {
            let raw = decode(&entry["path"]);
            let is_control = raw.ends_with(b"/state/runtime-launch-control.json");
            let is_bundle = raw
                .windows(b"/state/actions/".len())
                .any(|v| v == b"/state/actions/")
                && raw.ends_with(b".json");
            if entry["kind"] != "file"
                || !(if suffix == ".json" {
                    is_bundle
                } else {
                    is_control
                })
            {
                continue;
            }
            let original = &blobs[text(&entry["blob"])];
            let Ok(mut value) = serde_json::from_slice::<Value>(original) else {
                continue;
            };
            if !value.is_object() {
                continue;
            }
            let old_hash = sha(&serde_json::to_vec(&value).unwrap());
            bind_locations(&mut value, entries, root, captured);
            let mut bytes = relocate(&serde_json::to_vec(&value).unwrap(), captured, root);
            for (old, new) in &digests {
                bytes = replace(&bytes, String::as_bytes(old), String::as_bytes(new));
            }
            let prefix = if is_control {
                "runtime-launch-control-v1:"
            } else {
                "runtime-launch-manifest-v1:"
            };
            digests.insert(
                format!("{prefix}{old_hash}"),
                format!("{prefix}{}", sha(&bytes)),
            );
            fs::write(root.join(relative(raw)), bytes).unwrap();
        }
    }
    digests
}

fn expected(
    raw: &[u8],
    entries: &[Value],
    root: &Path,
    captured: &str,
    digests: &BTreeMap<String, String>,
    action: bool,
) -> Vec<u8> {
    let sentinel = b"\"__LITERAL_HISTORICAL_CHECKPOINT_CONTENT__\"";
    let content = if action {
        let value: Value = serde_json::from_slice(raw).unwrap();
        assert!(value["checkpoint"]["content"].is_string());
        let mut literal = encoded(&value["checkpoint"]["content"]);
        assert_eq!(literal.pop(), Some(b'\n'));
        assert_eq!(
            raw.windows(literal.len())
                .filter(|part| *part == literal)
                .count(),
            1
        );
        Some(literal)
    } else {
        None
    };
    // The checkpoint is a frozen historical document, not a location-bearing
    // authority record. Its exact bytes, revisions, scope and decision stay
    // literal even when action-location metadata is rebound for this host.
    let protected = content
        .as_ref()
        .map_or_else(|| raw.to_vec(), |content| replace(raw, content, sentinel));
    let mut bytes = if action {
        let quoted = encoded(&Value::String(root.to_str().unwrap().to_owned()));
        replace(
            &protected,
            captured.as_bytes(),
            &quoted[1..quoted.len() - 2],
        )
    } else {
        relocate(&protected, captured, root)
    };
    if action {
        // Only the original action-inspect guard emits OS identity triples.
        // Preserve the captured field order/ASCII pretty bytes by substituting
        // each typed location number at its original serialized field token.
        let mut value: Value = serde_json::from_slice(raw).unwrap();
        let old = value.clone();
        bind_locations(&mut value, entries, root, captured);
        fn tokens(old: &Value, new: &Value, bytes: &mut Vec<u8>) {
            match old {
                Value::Object(fields) => {
                    for (key, child) in fields {
                        if (key == "device" || key == "inode") && child.is_u64() {
                            for separator in [":", ": "] {
                                let from = format!("\"{key}\"{separator}{child}");
                                let to = format!("\"{key}\"{separator}{}", new[key]);
                                *bytes = replace(bytes, from.as_bytes(), to.as_bytes());
                            }
                        } else {
                            tokens(child, &new[key], bytes);
                        }
                    }
                }
                Value::Array(items) => {
                    for (i, child) in items.iter().enumerate() {
                        tokens(child, &new[i], bytes);
                    }
                }
                _ => {}
            }
        }
        tokens(&old, &value, &mut bytes);
    }
    for (old, new) in digests {
        bytes = replace(&bytes, old.as_bytes(), new.as_bytes());
    }
    if let Some(content) = content {
        bytes = replace(&bytes, sentinel, &content);
    }
    bytes
}

pub fn run(binary: &Path, suite: &str) {
    assert_eq!(sha(PROOF), PROOF_SHA);
    let proof: Value = serde_json::from_slice(PROOF).unwrap();
    assert_eq!(proof["historical_commit"], PIN);
    assert_eq!(text(&proof["corpus_sha256"]), sha(CORPUS));
    let corpus: Value = serde_json::from_slice(CORPUS).unwrap();
    assert_eq!(corpus["historical_commit"], PIN);
    assert_eq!(corpus["source_sha256"], proof["source_sha256"]);
    assert_eq!(corpus["source_sha256"].as_object().unwrap().len(), 29);
    let mut blobs = BTreeMap::new();
    for (hash, recipe) in corpus["blobs"].as_object().unwrap() {
        let length = recipe["length"].as_u64().unwrap() as usize;
        assert!(length <= 17 * 1024 * 1024);
        let mut raw = Vec::new();
        for part in recipe["parts"].as_array().unwrap() {
            if part.get("literal").is_some() {
                raw.extend(decode(&part["literal"]));
            } else {
                let unit = decode(&part["repeat"]);
                assert_eq!(unit.len(), 1);
                let count = part["count"].as_u64().unwrap() as usize;
                assert!(count <= length);
                raw.resize(raw.len().checked_add(count).unwrap(), unit[0]);
            }
            assert!(raw.len() <= length);
        }
        assert_eq!(raw.len(), length);
        assert_eq!(sha(&raw), *hash);
        blobs.insert(hash.clone(), raw);
    }
    let inventories = corpus["inventories"].as_object().unwrap();
    assert_eq!(
        inventories.len(),
        proof["inventory_sha256"].as_object().unwrap().len()
    );
    for (hash, inventory) in inventories {
        assert_eq!(sha(&encoded(inventory)), *hash);
        assert_eq!(text(&proof["inventory_sha256"][hash]), hash);
    }
    let data = &corpus["suites"][suite];
    let rows = data["cases"].as_array().unwrap();
    assert_eq!(
        rows.len(),
        match suite {
            "workspace" => 403,
            "guidance" => 177,
            _ => panic!("unknown checkpoint suite"),
        }
    );
    assert_eq!(
        rows.len() as u64,
        data["summary"]["cases"].as_u64().unwrap()
    );
    assert_eq!(data["ids"], proof["manifests"][suite]["ids"]);
    assert_eq!(data["summary"], proof["manifests"][suite]["summary"]);
    assert_eq!(
        serde_json::from_slice::<Value>(&blobs[text(&data["original_stdout"])]).unwrap(),
        data["summary"]
    );
    assert_eq!(
        rows.len(),
        proof["row_sha256"][suite].as_array().unwrap().len()
    );
    let run = Run::new();
    let root = run.path().join("scenario-root");
    let captured = text(&corpus["captured_root"]);
    let mut names = BTreeSet::new();
    let mut privileged_permission_skip = false;
    let mut counts = BTreeMap::<String, usize>::new();
    for (index, row) in rows.iter().enumerate() {
        let id = text(&row["id"]);
        assert!(names.insert(id));
        assert_eq!(row["id"], data["ids"][index]);
        assert_eq!(sha(&encoded(row)), text(&proof["row_sha256"][suite][index]));
        assert_eq!(row["inventory"], row["after_inventory"]);
        assert_eq!(row["repeat_equal"], true);
        let entries = inventories[text(&row["inventory"])].as_array().unwrap();
        let digests = install(&root, entries, &blobs, captured);
        let before = snapshot(&root);
        let mut locks = Vec::new();
        if matches!(
            id,
            "enabled-held-locks-not-acquired"
                | "runtime-location-through-root-alias"
                | "valid-claimed-head"
                | "valid-terminal-outcome"
                | "valid-runtime-held-locks"
        ) || id.starts_with("bundle-children-ignored-")
        {
            for name in [".workspace.lock", ".runtime-transport.lock"] {
                let file = File::open(root.join("runtime-control/state").join(name)).unwrap();
                use std::os::fd::AsRawFd;
                assert_eq!(
                    unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) },
                    0
                );
                locks.push(file);
            }
        } else if id == "held-workspace-lock" {
            let cwd = PathBuf::from(OsString::from_vec(relocate(
                &decode(&row["cwd"]),
                captured,
                &root,
            )));
            let file = File::open(cwd.join("state/.workspace.lock")).unwrap();
            use std::os::fd::AsRawFd;
            assert_eq!(
                unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) },
                0
            );
            locks.push(file);
        }
        let permission = row["permission"] == true;
        let denied = root.join("denied-parent");
        let denied_mode = if permission {
            fs::metadata(&denied).unwrap().mode() & 0o7777
        } else {
            0
        };
        if permission {
            fs::set_permissions(&denied, fs::Permissions::from_mode(0o0)).unwrap();
        }
        let denied_guard = permission.then(|| DeniedParent {
            path: denied.clone(),
            mode: denied_mode,
        });
        if permission && fs::metadata(denied.join("candidate/coven.json")).is_ok() {
            privileged_permission_skip = true;
            drop(denied_guard);
            assert_eq!(
                snapshot(&root),
                before,
                "privileged permission probe effects"
            );
            counts.insert("permission_probe_skipped_privileged_access".into(), 1);
            continue;
        }
        let mut command = Command::new(binary);
        for arg in row["argv"].as_array().unwrap() {
            command.arg(OsString::from_vec(relocate(&decode(arg), captured, &root)));
        }
        command
            .current_dir(OsString::from_vec(relocate(
                &decode(&row["cwd"]),
                captured,
                &root,
            )))
            .env_clear()
            .env("PATH", root.join("no-tools"))
            .env("PYTHONPATH", root.join("no-python"))
            .env("TMPDIR", run.path())
            .env("LANG", "C.UTF-8")
            .env("LC_ALL", "C.UTF-8");
        for (key, value) in row["environment"].as_object().unwrap() {
            command.env(
                key,
                OsString::from_vec(relocate(text(value).as_bytes(), captured, &root)),
            );
        }
        command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .process_group(0);
        let filter = readonly_filter();
        unsafe {
            command.pre_exec(move || {
                if libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                let program = libc::sock_fprog {
                    len: filter.len().try_into().unwrap(),
                    filter: filter.as_ptr() as *mut _,
                };
                if libc::prctl(libc::PR_SET_SECCOMP, libc::SECCOMP_MODE_FILTER, &program) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let deadline = Instant::now() + Duration::from_secs(15);
        let mut child = Child(command.spawn().unwrap());
        let (completed, results) = std::sync::mpsc::channel();
        fn drain(
            mut stream: impl Read + std::os::fd::AsRawFd + Send + 'static,
            deadline: Instant,
            completed: std::sync::mpsc::Sender<std::io::Result<Vec<u8>>>,
        ) -> std::thread::JoinHandle<()> {
            let flags = unsafe { libc::fcntl(stream.as_raw_fd(), libc::F_GETFL) };
            assert!(flags >= 0);
            assert_eq!(
                unsafe { libc::fcntl(stream.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK) },
                0
            );
            std::thread::spawn(move || {
                let mut raw = Vec::new();
                let mut buffer = [0; 65536];
                let result = loop {
                    let remaining = deadline.saturating_duration_since(Instant::now());
                    if remaining.is_zero() {
                        break Err(std::io::Error::new(
                            std::io::ErrorKind::TimedOut,
                            "checkpoint CLI pipe deadline",
                        ));
                    }
                    let capacity = (2 * 1024 * 1024 + 1 - raw.len()).min(buffer.len());
                    match stream.read(&mut buffer[..capacity]) {
                        Ok(0) => break Ok(raw),
                        Ok(count) => {
                            raw.extend_from_slice(&buffer[..count]);
                            if raw.len() > 2 * 1024 * 1024 {
                                break Ok(raw);
                            }
                        }
                        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                            std::thread::sleep(remaining.min(Duration::from_millis(5)));
                        }
                        Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                        Err(error) => break Err(error),
                    }
                };
                // The descriptor is closed before publishing completion. Even
                // timeout cleanup joins cannot wait on a blocked pipe read.
                drop(stream);
                let _ = completed.send(result);
            })
        }
        let (stdout_completed, stdout_results) = std::sync::mpsc::channel();
        let stdout = drain(child.0.stdout.take().unwrap(), deadline, stdout_completed);
        let stderr = drain(child.0.stderr.take().unwrap(), deadline, completed);
        let status = loop {
            if let Some(status) = child.0.try_wait().unwrap() {
                break status;
            }
            if Instant::now() >= deadline {
                drop(child);
                stdout.join().unwrap();
                stderr.join().unwrap();
                panic!("{suite}/{id} timed out");
            }
            std::thread::sleep(Duration::from_millis(5));
        };
        let output =
            stdout_results.recv_timeout(deadline.saturating_duration_since(Instant::now()));
        let errors = results.recv_timeout(deadline.saturating_duration_since(Instant::now()));
        drop(child);
        stdout.join().unwrap();
        stderr.join().unwrap();
        let stdout = output
            .expect("checkpoint CLI stdout completion deadline")
            .expect("checkpoint CLI stdout read");
        let stderr = errors
            .expect("checkpoint CLI stderr completion deadline")
            .expect("checkpoint CLI stderr read");
        drop(denied_guard);
        assert_eq!(snapshot(&root), before, "{suite}/{id} filesystem effects");
        assert!(stdout.len() <= 2 * 1024 * 1024 && stderr.len() <= 2 * 1024 * 1024);
        let native = &row["native"];
        if native["code"] == -1 {
            assert!(
                status.code().is_some_and(|code| code != 0),
                "{suite}/{id}: killed or successful CLI"
            );
        } else {
            assert_eq!(
                status.code().map(i64::from),
                native["code"].as_i64(),
                "{suite}/{id}: {}",
                String::from_utf8_lossy(&stderr)
            );
        }
        if native["code"] == 0 {
            assert!(stderr.is_empty(), "{suite}/{id}");
            if native["help"] == true {
                let output = std::str::from_utf8(&stdout).unwrap();
                assert!(output.contains(if suite == "guidance" {
                    "Usage: coven next"
                } else {
                    "Usage:"
                }));
                if suite == "workspace" {
                    assert!(output.contains("checkpoint inspect") && output.contains("--json"));
                }
            } else {
                let expected = expected(
                    &blobs[text(&native["stdout"])],
                    entries,
                    &root,
                    captured,
                    &digests,
                    id == "action-still-ignores-config",
                );
                assert_eq!(stdout, expected, "{suite}/{id} complete stdout bytes");
            }
        } else {
            assert!(stdout.is_empty(), "{suite}/{id} fatal stdout");
            if native["parser"] == true {
                assert!(
                    String::from_utf8_lossy(&stderr).contains("error:"),
                    "{suite}/{id}"
                );
            } else if let Some(error) = native["error"].as_str() {
                assert_eq!(
                    stderr,
                    format!("[ERROR] {error}\n").as_bytes(),
                    "{suite}/{id}"
                );
            } else {
                assert!(!stderr.is_empty(), "{suite}/{id}");
            }
        }
        if row["no_internal"] == true {
            assert!(!String::from_utf8_lossy(&stdout).contains("__coven_checkpoint_operand_"));
            assert!(!String::from_utf8_lossy(&stderr).contains("__coven_checkpoint_operand_"));
        }
        *counts.entry(text(&row["category"]).into()).or_default() += 1;
        if native["profile"].is_string() {
            if suite == "workspace" {
                let category = if row["reference"]["code"] == 0 {
                    "profile_python_success"
                } else {
                    "profile_python_error"
                };
                *counts.entry(category.into()).or_default() += 1;
            }
            if native["parser"] == true {
                *counts.entry("profile_parser_refusals".into()).or_default() += 1;
            }
        }
        if permission {
            assert_eq!(id, "permission-denied-marker-cwd-selection");
            assert!(
                row["reference"]["code"] == "uncaught_permission_error"
                    || row["reference"]["code"] == 1
            );
            let category = if row["reference"]["code"] == "uncaught_permission_error" {
                "permission_python_uncaught"
            } else {
                "permission_python_cwd_selected"
            };
            *counts.entry(category.into()).or_default() += 1;
        }
        drop(locks);
    }
    let mut expected_counts = data["summary"]["counts"].clone();
    if privileged_permission_skip {
        let expected = expected_counts.as_object_mut().unwrap();
        expected.remove("permission_probe_cases");
        expected.remove("permission_python_cwd_selected");
        expected.remove("permission_python_uncaught");
        expected.insert(
            "permission_probe_skipped_privileged_access".into(),
            1.into(),
        );
    }
    assert_eq!(serde_json::to_value(&counts).unwrap(), expected_counts);
    fs::remove_dir_all(root).unwrap();
    println!(
        "native checkpoint {suite}: {} original CLI cases, {counts:?}",
        rows.len()
    );
}
