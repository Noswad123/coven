//! Historical CLI/effect replay plus real process/Unix-socket concurrency.
//! No Python, installed providers, discovery, or production encoders for goldens.
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::{CString, OsString},
    fs,
    io::{self, Read},
    os::fd::AsRawFd,
    os::unix::{
        ffi::{OsStrExt, OsStringExt},
        fs::{FileTypeExt, MetadataExt, PermissionsExt, symlink},
        process::CommandExt,
    },
    path::{Component, Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const CORPUS: &[u8] = include_bytes!("../retirement/fixtures/integration_observation_group.json");
const PROOF: &[u8] =
    include_bytes!("../retirement/fixtures/integration_observation_group_provenance.json");
const PROOF_SHA: &str = "42bc058efcb2b0bc4271d500ffb6dfe6faf382416578369f01452b541ddc4b10";
const PIN: &str = "a6ab8bfa27a069e21bb6126c1a40f453b5dae252";
const RUNTIME: &str = "616fed3e-ae7f-41a0-99e5-80546d659d76";
const HUGE: &str = "1234567890123456789012345678901234567890123456789012345678901234567890123456789012345678901234567890";
const OPAQUE: &str = "__GROUP_RAW_100_DIGIT_INTEGER__";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Corpus {
    schema_version: u32,
    historical_commit: String,
    captured_root: String,
    epoch_ms: i64,
    endpoint: Stat,
    cases: Vec<String>,
    sequential_cases: Vec<String>,
    sequential_rows: usize,
    sequential_routes: BTreeMap<String, usize>,
    sequential_requests: usize,
    sequential_final: Inventory,
    processes: Vec<ProcessReference>,
    cas_reserve_race: Value,
    rows: Vec<Row>,
    blobs: BTreeMap<String, Blob>,
    r#final: Inventory,
    route_calls: BTreeMap<String, usize>,
    socket_requests: usize,
    source_sha256: BTreeMap<String, String>,
    owner_gates: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ProcessReference {
    scenario: String,
    argv: Vec<String>,
    code: i32,
    stdout: String,
    stderr: String,
    requests: Vec<Value>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Row {
    id: String,
    scenario: String,
    argv: Vec<String>,
    cwd: String,
    before: Inventory,
    after: Inventory,
    unchanged: bool,
    code: i32,
    stdout: String,
    stderr: String,
    requests: Vec<Value>,
    revision_protocols: BTreeMap<String, String>,
    file_stats: BTreeMap<String, Stat>,
}

#[derive(Deserialize, Clone)]
#[serde(deny_unknown_fields)]
struct Stat {
    device: u64,
    inode: u64,
    #[serde(default)]
    uid: Option<u32>,
}

type Inventory = BTreeMap<String, Entry>;

#[derive(Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Entry {
    mode: u32,
    kind: String,
    blob: Option<String>,
    target: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Blob {
    length: usize,
    parts: Vec<Part>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Part {
    Literal { literal: String },
    Repeat { byte: u8, count: usize },
}

fn sha(raw: &[u8]) -> String {
    format!("{:x}", Sha256::digest(raw))
}

fn decode(value: &str) -> Vec<u8> {
    let raw = STANDARD.decode(value).unwrap();
    assert_eq!(STANDARD.encode(&raw), value);
    raw
}

// Keep arbitrary authority integers opaque; serde_json's f64 fallback must never
// round a declaration, a protocol preimage, or a wire extension.
fn parse(raw: &[u8]) -> Value {
    let text = std::str::from_utf8(raw).unwrap();
    assert!(!text.contains(OPAQUE));
    serde_json::from_str(&text.replace(HUGE, &format!("\"{OPAQUE}\""))).unwrap()
}

fn wire(value: &Value) -> String {
    serde_json::to_string(value)
        .unwrap()
        .replace(&format!("\"{OPAQUE}\""), HUGE)
}

fn manifest() -> Vec<String> {
    let mut names: Vec<String> = [
        "fresh-native-init-uninitialized-read",
        "create-confirmed-noop-no-rewrite",
        "snapshot-add-schema-one-and-unchanged",
        "static-two-target-payload-and-counter-replay",
        "process-requires-rebind-promotes-schema-two",
        "mixed-strict-publication-process-bracket",
        "mixed-strict-rejects-malformed-legacy-before-process",
        "remove-preserves-counter-no-label-clear",
        "process-only-generic-malformed-legacy",
        "expected-terminal-missing-before-process-query",
        "frozen-endpoint-mismatch-before-process-query",
        "aggregate-one-MiB-process-read-budget",
        "unsafe-attach-preserves-schema-two",
        "busy-attach-promotes-schema-three-and-noop",
        "status-busy-and-live-actual-annotation-deadline",
        "rebind-clears-live-declaration-not-participant",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect();
    let modes = [
        "unknown",
        "absent",
        "stale",
        "future",
        "unsafe",
        "tampered",
        "unselected-schema",
    ];
    names.extend(modes.map(|mode| format!("live-source-{mode}-role-only")));
    names.extend(
        [
            "unknown-attach-accepted",
            "static-never-opens-attachments",
            "detach-missing-source-no-rewrite-on-confirmation",
        ]
        .map(str::to_owned),
    );
    names.push("observe-djinn-live-busy".into());
    names.extend(modes.map(|mode| format!("observe-djinn-live-{mode}")));
    names.extend(
        [
            "observe-kitsune-strict-and-process-generic",
            "actual-selected-parent-alias",
        ]
        .map(str::to_owned),
    );
    names.extend(
        ["None", "False", "1", "'true'"].map(|mode| format!("literal-deadline-capability-{mode}")),
    );
    names.extend(
        [
            "static-without-deadline-capability",
            "disabled-source-no-burn",
        ]
        .map(str::to_owned),
    );
    names.extend(
        [
            "lost", "eof-open", "no-eof", "wrong-id", "trailing", "error",
        ]
        .map(|mode| format!("ack-{mode}-whole-cycle-burn-no-retry")),
    );
    names.extend(
        [
            "public-one-MiB-budget-before-reservation",
            "ignored-100-digit-wire-extensions-snapshot-process-ack",
            "100-digit-authority-endpoint-read-mutate-preserve",
        ]
        .map(str::to_owned),
    );
    for a in ["path", "device", "inode"] {
        for b in ["path", "device", "inode"] {
            for c in ["path", "device", "inode"] {
                if a != b && b != c && a != c {
                    names.push(format!(
                        "reservation-declaration-endpoint-order-{a}-{b}-{c}"
                    ));
                }
            }
        }
    }
    names.extend(
        [
            "create-selector",
            "create-display",
            "add-selector",
            "add-pane",
            "remove-selector",
            "attach-v4-pin",
            "detach-selector",
            "publish-duration",
        ]
        .map(|name| format!("invalid-prelock-{name}")),
    );
    names.extend(
        [
            "relative-socket",
            "dotdot-socket",
            "typed-duration",
            "typed-timeout",
            "typed-budget",
            "bad-utf8",
        ]
        .map(|name| format!("badargs-{name}")),
    );
    names.extend(
        ["missing", "regular", "symlink", "unsafe"]
            .map(|mode| format!("invalid-endpoint-no-fallback-{mode}")),
    );
    assert_eq!(names.len(), 75);
    names
}

fn relative(name: &str) -> &Path {
    let path = Path::new(name);
    assert!(
        !name.is_empty()
            && path
                .components()
                .all(|part| matches!(part, Component::Normal(_)))
    );
    path
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis()
        .try_into()
        .unwrap()
}

fn timestamp_ms(text: &str) -> i64 {
    assert!(
        text.ends_with('Z') || text.ends_with("+00:00"),
        "UTC receipt: {text}"
    );
    assert_eq!(&text[4..5], "-");
    assert_eq!(&text[10..11], "T");
    let number = |a, b| text[a..b].parse::<i32>().unwrap();
    let mut value: libc::tm = unsafe { std::mem::zeroed() };
    value.tm_year = number(0, 4) - 1900;
    value.tm_mon = number(5, 7) - 1;
    value.tm_mday = number(8, 10);
    value.tm_hour = number(11, 13);
    value.tm_min = number(14, 16);
    value.tm_sec = number(17, 19);
    let seconds = unsafe { libc::timegm(&mut value) };
    let fraction: String = text[19..]
        .strip_prefix('.')
        .unwrap_or("")
        .chars()
        .take_while(char::is_ascii_digit)
        .take(3)
        .collect();
    let millis = if fraction.is_empty() {
        0
    } else {
        format!("{fraction:0<3}").parse::<i64>().unwrap()
    };
    seconds as i64 * 1000 + millis
}

static CHILD_CLEANUP_FAILED: AtomicBool = AtomicBool::new(false);

struct OwnedChild {
    child: Child,
    group: Option<libc::pid_t>,
}

impl OwnedChild {
    fn spawn(command: &mut Command) -> Self {
        command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .process_group(0);
        let child = command.spawn().unwrap();
        let owned = Self {
            group: Some(child.id() as libc::pid_t),
            child,
        };
        for fd in [
            owned.child.stdout.as_ref().unwrap().as_raw_fd(),
            owned.child.stderr.as_ref().unwrap().as_raw_fd(),
        ] {
            let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
            assert!(flags >= 0);
            assert_eq!(
                unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) },
                0
            );
        }
        owned
    }

    fn signal(&self, signal: i32) {
        assert_eq!(
            unsafe { libc::kill(self.child.id() as libc::pid_t, signal) },
            0
        );
    }

    fn diagnostics(&mut self) -> String {
        fn available(pipe: &mut Option<impl Read>) -> String {
            let mut data = Vec::new();
            let mut buffer = [0; 2048];
            for _ in 0..8 {
                let Some(pipe) = pipe.as_mut() else {
                    break;
                };
                match pipe.read(&mut buffer) {
                    Ok(0) => break,
                    Ok(count) => data.extend_from_slice(&buffer[..count]),
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                    Err(error) => {
                        return format!("{} [read error: {error}]", String::from_utf8_lossy(&data));
                    }
                }
            }
            format!(
                "{}{}",
                String::from_utf8_lossy(&data),
                if data.len() == 16384 {
                    " [diagnostic truncated]"
                } else {
                    ""
                }
            )
        }
        format!(
            "pid={} group={:?} status={:?}\nstdout: {:?}\nstderr: {:?}",
            self.child.id(),
            self.group,
            self.child.try_wait(),
            available(&mut self.child.stdout),
            available(&mut self.child.stderr)
        )
    }

    fn finish(&mut self, timeout: Duration) -> (i32, Vec<u8>, Vec<u8>) {
        self.try_finish(timeout)
            .expect("native fixture child/pipe completion failed")
    }

    fn try_finish(&mut self, timeout: Duration) -> io::Result<(i32, Vec<u8>, Vec<u8>)> {
        fn drain(
            stream: &mut Option<impl Read>,
            data: &mut Vec<u8>,
            end: Instant,
        ) -> io::Result<()> {
            let mut buffer = [0; 8192];
            while let Some(pipe) = stream.as_mut() {
                if Instant::now() >= end {
                    return Err(io::ErrorKind::TimedOut.into());
                }
                match pipe.read(&mut buffer) {
                    Ok(0) => {
                        *stream = None;
                    }
                    Ok(count) => {
                        data.extend_from_slice(&buffer[..count]);
                        if data.len() > 2 * 1024 * 1024 {
                            return Err(io::Error::other("native fixture output exceeds limit"));
                        }
                    }
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                    Err(error) => return Err(error),
                }
            }
            Ok(())
        }
        let end = Instant::now() + timeout;
        let result = (|| {
            let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
            loop {
                if Instant::now() >= end {
                    return Err(io::ErrorKind::TimedOut.into());
                }
                drain(&mut self.child.stdout, &mut stdout, end)?;
                drain(&mut self.child.stderr, &mut stderr, end)?;
                if let Some(status) = self.child.try_wait()? {
                    if self.child.stdout.is_none() && self.child.stderr.is_none() {
                        return Ok((status.code().unwrap_or(-1), stdout, stderr));
                    }
                }
                std::thread::sleep(
                    Duration::from_millis(5).min(end.saturating_duration_since(Instant::now())),
                );
            }
        })();
        // The leader's status does not relinquish ownership of descendants or
        // their inherited pipes. Stop/reap before the fixture directory can drop.
        self.stop()?;
        result
    }

    fn stop(&mut self) -> io::Result<()> {
        let Some(group) = self.group else {
            return Ok(());
        };
        let killed = unsafe { libc::kill(-group, libc::SIGKILL) };
        if killed != 0 {
            let error = io::Error::last_os_error();
            if error.raw_os_error() != Some(libc::ESRCH) {
                return Err(error);
            }
        }
        self.child.stdout.take();
        self.child.stderr.take();
        let end = Instant::now() + Duration::from_secs(2);
        loop {
            let leader_reaped = self.child.try_wait()?.is_some();
            // Normally descendants are reaped by their OS parent. The isolated
            // Linux probe adopts them, so reap any owned, adopted group members.
            if leader_reaped {
                loop {
                    if Instant::now() >= end {
                        return Err(io::Error::new(
                            io::ErrorKind::TimedOut,
                            format!("fixture process group {group} reap timed out"),
                        ));
                    }
                    let result =
                        unsafe { libc::waitpid(-group, std::ptr::null_mut(), libc::WNOHANG) };
                    if result > 0 {
                        continue;
                    }
                    if result < 0 {
                        let error = io::Error::last_os_error();
                        if error.kind() == io::ErrorKind::Interrupted {
                            continue;
                        }
                        if error.raw_os_error() != Some(libc::ECHILD) {
                            return Err(error);
                        }
                    }
                    break;
                }
            }
            let exists = unsafe { libc::kill(-group, 0) };
            if leader_reaped && exists != 0 {
                let error = io::Error::last_os_error();
                if error.raw_os_error() != Some(libc::ESRCH) {
                    return Err(error);
                }
                self.group = None;
                return Ok(());
            }
            if Instant::now() >= end {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    format!("fixture process group {group} cleanup timed out"),
                ));
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

impl Drop for OwnedChild {
    fn drop(&mut self) {
        if let Err(error) = self.stop() {
            CHILD_CLEANUP_FAILED.store(true, Ordering::Relaxed);
            eprintln!(
                "group fixture cleanup failed for owned group {:?}: {error}",
                self.group
            );
            if !std::thread::panicking() {
                panic!("owned fixture process group remains");
            }
        }
    }
}

pub fn pipe_probe() {
    if std::env::var("COVEN_GROUP_PIPE_PROBE_ROLE").as_deref() == Ok("leader") {
        let pid = unsafe { libc::fork() };
        assert!(pid >= 0);
        if pid == 0 {
            // Only async-signal-safe syscalls after fork from the test harness.
            loop {
                unsafe {
                    libc::pause();
                }
            }
        }
        unsafe {
            libc::_exit(0);
        }
    }
    #[cfg(target_os = "linux")]
    assert_eq!(
        unsafe { libc::prctl(libc::PR_SET_CHILD_SUBREAPER, 1, 0, 0, 0) },
        0
    );
    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .env_clear()
        .env("COVEN_GROUP_PIPE_PROBE_ROLE", "leader")
        .args([
            "--exact",
            "integration_observation_group_pipe_probe",
            "--ignored",
            "--nocapture",
        ]);
    let mut child = OwnedChild::spawn(&mut command);
    let group = child.group.unwrap();
    let started = Instant::now();
    let error = child.try_finish(Duration::from_millis(300)).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::TimedOut);
    assert_eq!(
        child.child.try_wait().unwrap().unwrap().code(),
        Some(0),
        "leader must exit independently of timeout cleanup"
    );
    assert!(child.group.is_none(), "descendant group not cleaned");
    assert_eq!(unsafe { libc::kill(-group, 0) }, -1);
    assert_eq!(io::Error::last_os_error().raw_os_error(), Some(libc::ESRCH));
    assert!(started.elapsed() < Duration::from_secs(3));
}

struct Run(Option<tempfile::TempDir>);

impl Run {
    fn new() -> Self {
        let configured_cache = std::env::var_os("XDG_CACHE_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").unwrap()).join(".cache"))
            .join("agent-test-runs")
            .canonicalize()
            .unwrap();
        // Gate HOME/cache roots can themselves be nested under agent-test-runs.
        // Keep the actual canonical socket address within sockaddr_un, rather
        // than creating an alias that would change the frozen path semantics.
        let address: libc::sockaddr_un = unsafe { std::mem::zeroed() };
        let cache = configured_cache.ancestors().find(|base| {
            base.file_name().is_some_and(|name| name == "agent-test-runs")
                && base.join("og-XXXXXX/w-h/peer/s").as_os_str().as_bytes().len() < address.sun_path.len()
        }).unwrap_or_else(|| panic!("no agent-test-runs ancestor supports the private Unix socket: cache={} sun_path_bytes={}", configured_cache.display(), address.sun_path.len())).to_owned();
        assert!(!cache.starts_with("/tmp") && !cache.starts_with("/dev/shm"));
        #[cfg(target_os = "linux")]
        {
            let path = CString::new(cache.as_os_str().as_bytes()).unwrap();
            let mut info = std::mem::MaybeUninit::<libc::statfs>::uninit();
            assert_eq!(unsafe { libc::statfs(path.as_ptr(), info.as_mut_ptr()) }, 0);
            let info = unsafe { info.assume_init() };
            assert_ne!(info.f_type, libc::TMPFS_MAGIC);
            assert_ne!(info.f_type as u32, 0x8584_58f6);
            assert!(u128::from(info.f_bavail) * info.f_bsize as u128 > 128 * 1024 * 1024);
        }
        Self(Some(
            tempfile::Builder::new()
                .prefix("og-")
                .rand_bytes(6)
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
            if CHILD_CLEANUP_FAILED.load(Ordering::Relaxed) {
                let path = run.keep();
                eprintln!(
                    "retained group run {}: owned process cleanup failed; remove only after verifying the reported process group is no longer active",
                    path.display()
                );
                if !std::thread::panicking() {
                    panic!("owned group run retained for cleanup safety");
                }
                return;
            }
            let path = run.path().to_owned();
            if let Err(error) = run.close() {
                eprintln!("group run cleanup failed at {}: {error}", path.display());
                if !std::thread::panicking() {
                    panic!("owned group artifacts remain");
                }
            }
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
struct Node {
    mode: u32,
    inode: u64,
    mtime: (i64, i64),
    data: Vec<u8>,
}

fn tree(root: &Path) -> BTreeMap<PathBuf, Node> {
    fn visit(root: &Path, dir: &Path, nodes: &mut BTreeMap<PathBuf, Node>) {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            let meta = fs::symlink_metadata(&path).unwrap();
            if meta.is_dir() {
                visit(root, &path, nodes);
                continue;
            }
            let data = if meta.is_file() {
                fs::read(&path).unwrap()
            } else if meta.file_type().is_symlink() {
                fs::read_link(&path)
                    .unwrap()
                    .as_os_str()
                    .as_bytes()
                    .to_vec()
            } else {
                panic!("unexpected workspace special file")
            };
            nodes.insert(
                path.strip_prefix(root).unwrap().to_owned(),
                Node {
                    mode: meta.mode(),
                    inode: meta.ino(),
                    mtime: (meta.mtime(), meta.mtime_nsec()),
                    data,
                },
            );
        }
    }
    let mut nodes = BTreeMap::new();
    visit(root, root, &mut nodes);
    nodes
}

struct Driver<'a> {
    binary: &'a Path,
    root: PathBuf,
    home: PathBuf,
    corpus: &'a Corpus,
    blobs: BTreeMap<String, Vec<u8>>,
    bindings: BTreeMap<String, String>,
    epoch: i64,
    cli_calls: usize,
    socket_calls: usize,
    routes: BTreeMap<String, usize>,
}

impl Driver<'_> {
    fn socket(&self) -> PathBuf {
        self.home.join("peer/s")
    }
    fn source(&self) -> PathBuf {
        self.home.join(format!("private/{RUNTIME}.json"))
    }
    fn authority(&self) -> PathBuf {
        self.root.join("w/state/groups.json")
    }
    fn state(&self) -> Value {
        parse(&fs::read(self.authority()).unwrap())
    }
    fn records(&self) -> Vec<Value> {
        fs::read_to_string(self.home.join("peer/calls.jsonl"))
            .unwrap_or_default()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }
    fn command(&self, program: &Path, cwd: &Path) -> Command {
        let mut command = Command::new(program);
        command
            .current_dir(cwd)
            .env_clear()
            .env("HOME", &self.home)
            .env("PATH", self.root.join("bin"))
            .env("TMPDIR", self.root.join("tmp"))
            .env("SHELL", "/bin/sh")
            .env("LANG", "C.UTF-8")
            .env("LC_ALL", "C.UTF-8")
            .env("TERM", "dumb")
            .env("KITSUNE_SOCKET_PATH", "/must-not-select")
            .env("KITSUNE_CLIENT_SOCKET_PATH", "/must-not-select");
        command
    }
    fn invoke(&mut self, args: &[OsString], cwd: &Path) -> (i32, Vec<u8>, Vec<u8>) {
        self.cli_calls += 1;
        let mut command = self.command(self.binary, cwd);
        command.args(args);
        OwnedChild::spawn(&mut command).finish(Duration::from_secs(12))
    }
    fn wait(&self, timeout: u64, case: &str, child: &mut OwnedChild, predicate: impl Fn() -> bool) {
        let end = Instant::now() + Duration::from_secs(timeout);
        while !predicate() {
            if !matches!(child.child.try_wait(), Ok(None)) || Instant::now() >= end {
                panic!(
                    "group fixture barrier failed: case={case} deadline={timeout}s cli_calls={} requests={}\nroot={} HOME={} TMPDIR={}\nready={} exists={} socket={} socket_metadata={:?}\ncalls={} bytes={:?}\n{}",
                    self.cli_calls,
                    self.socket_calls,
                    self.root.display(),
                    self.home.display(),
                    self.root.join("tmp").display(),
                    self.home.join("peer/ready").display(),
                    self.home.join("peer/ready").exists(),
                    self.socket().display(),
                    fs::symlink_metadata(self.socket()),
                    self.home.join("peer/calls.jsonl").display(),
                    fs::metadata(self.home.join("peer/calls.jsonl")).map(|meta| meta.len()),
                    child.diagnostics()
                );
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn bind_text(&self, text: &str) -> String {
        let mut value = text.replace(&self.corpus.captured_root, self.root.to_str().unwrap());
        for (old, new) in &self.bindings {
            value = value.replace(old, new);
        }
        value
    }

    fn raw(&self, identity: &str) -> Vec<u8> {
        let raw = &self.blobs[identity];
        match std::str::from_utf8(raw) {
            Ok(text) => self.bind_text(text).into_bytes(),
            Err(_) => raw.clone(),
        }
    }

    fn install(&self, previous: &Inventory, next: &Inventory) {
        for (name, entry) in previous.iter().rev() {
            if next.get(name) == Some(entry) {
                continue;
            }
            let path = self.root.join(relative(name));
            if next.get(name).is_none_or(|next| next.kind != entry.kind) {
                if entry.kind == "directory" {
                    fs::remove_dir(&path).unwrap();
                } else {
                    fs::remove_file(&path).unwrap();
                }
            }
        }
        for (name, entry) in next {
            if previous.get(name) == Some(entry) {
                continue;
            }
            let path = self.root.join(relative(name));
            match entry.kind.as_str() {
                "directory" => {
                    if !path.exists() {
                        fs::create_dir(&path).unwrap();
                    }
                }
                "file" => fs::write(&path, self.raw(entry.blob.as_ref().unwrap())).unwrap(),
                "symlink" => {
                    if fs::symlink_metadata(&path).is_ok() {
                        fs::remove_file(&path).unwrap();
                    }
                    symlink(self.bind_text(entry.target.as_ref().unwrap()), &path).unwrap();
                }
                "fifo" => {
                    let name = CString::new(path.as_os_str().as_bytes()).unwrap();
                    assert_eq!(
                        unsafe { libc::mkfifo(name.as_ptr(), entry.mode as libc::mode_t) },
                        0
                    );
                }
                kind => panic!("unexpected captured input kind {kind}"),
            }
            if entry.kind != "symlink" {
                fs::set_permissions(&path, fs::Permissions::from_mode(entry.mode)).unwrap();
            }
        }
    }

    fn bind_stat_fields(&self, text: &str) -> String {
        // Only the captured endpoint identities, not arbitrary integer leaves.
        let meta = fs::metadata(self.socket()).unwrap();
        let mut replacements = Vec::new();
        for (key, old, new) in [
            ("device", self.corpus.endpoint.device, meta.dev()),
            ("inode", self.corpus.endpoint.inode, meta.ino()),
            ("inode", self.corpus.endpoint.inode + 1, meta.ino() + 1),
        ] {
            let token = format!("\"{key}\"");
            for (at, _) in text.match_indices(&token) {
                let tail = text[at + token.len()..].trim_start();
                let Some(tail) = tail.strip_prefix(':') else {
                    continue;
                };
                let tail = tail.trim_start();
                let length = tail.bytes().take_while(u8::is_ascii_digit).count();
                if tail[..length] != old.to_string() {
                    continue;
                }
                assert!(
                    tail[length..]
                        .starts_with(|c: char| c.is_ascii_whitespace() || c == ',' || c == '}')
                );
                let start = text.len() - tail.len();
                replacements.push((start, start + length, new.to_string()));
            }
        }
        replacements.sort_by_key(|(start, _, _)| *start);
        let mut result = text.to_owned();
        for (start, end, new) in replacements.into_iter().rev() {
            result.replace_range(start..end, &new);
        }
        result
    }

    fn expected_raw(&self, identity: &str) -> Vec<u8> {
        let raw = self.raw(identity);
        match std::str::from_utf8(&raw) {
            Ok(text) => self.bind_stat_fields(text).into_bytes(),
            Err(_) => raw,
        }
    }

    fn metadata(
        &mut self,
        expected: &Value,
        actual: &Value,
        before: Option<&Value>,
        low: i64,
        high: i64,
    ) {
        fn uuid(text: &str) {
            assert_eq!(text.len(), 36);
            for (index, byte) in text.bytes().enumerate() {
                if [8, 13, 18, 23].contains(&index) {
                    assert_eq!(byte, b'-');
                } else {
                    assert!(byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte));
                }
            }
            assert_eq!(&text[14..15], "4");
            assert!(["8", "9", "a", "b"].contains(&&text[19..20]));
        }
        fn leaves(value: &Value, path: String, out: &mut Vec<(String, String, bool)>) {
            match value {
                Value::Object(object) => {
                    for (key, value) in object {
                        let pointer = format!("{path}/{key}");
                        if ["workspace_id", "group_id", "participant_id"].contains(&key.as_str()) {
                            out.push((pointer, value.as_str().unwrap().to_owned(), true));
                        } else if (key == "observed_at" && path.ends_with("/binding/evidence"))
                            || (key == "attached_at" && path.ends_with("/live_attachment"))
                        {
                            out.push((pointer, value.as_str().unwrap().to_owned(), false));
                        } else {
                            leaves(value, pointer, out);
                        }
                    }
                }
                Value::Array(array) => {
                    for (index, value) in array.iter().enumerate() {
                        leaves(value, format!("{path}/{index}"), out);
                    }
                }
                _ => (),
            }
        }
        let mut slots = Vec::new();
        leaves(expected, String::new(), &mut slots);
        for (pointer, captured, identity) in slots {
            if self.bindings.contains_key(&captured) {
                continue;
            }
            let new = actual.pointer(&pointer).unwrap().as_str().unwrap();
            let old = before
                .and_then(|value| value.pointer(&pointer))
                .and_then(Value::as_str);
            if old == Some(captured.as_str()) {
                continue;
            }
            if identity {
                uuid(&captured);
                uuid(new);
                assert!(
                    !self.bindings.values().any(|value| value == new),
                    "identity reused"
                );
            } else {
                let stamp = timestamp_ms(new);
                assert!(low - 100 <= stamp && stamp <= high + 100);
                assert!(timestamp_ms(&captured).abs_diff(self.corpus.epoch_ms) < 1000);
            }
            self.bindings.insert(captured, new.to_owned());
        }
    }

    fn report(&self, actual: &Value, expected: &Value, low: i64, high: i64, path: &str) {
        let key = path.rsplit('/').next().unwrap();
        if ["started_at", "observed_at", "sample_received_at"].contains(&key)
            && !path.split('/').any(|part| part == "binding")
        {
            let value = timestamp_ms(actual.as_str().unwrap());
            assert!(
                low - 100 <= value && value <= high + 100,
                "{path}: {actual}"
            );
            assert!(expected.is_string());
            return;
        }
        if key == "duration_ms" {
            let duration = actual.as_f64().unwrap();
            assert!(0.0 <= duration && duration <= (high - low + 100) as f64);
            assert!(expected.as_f64().unwrap() >= 0.0);
            return;
        }
        if key == "expires_in_ms" {
            let a = actual.as_u64().unwrap();
            let b = expected.as_u64().unwrap();
            assert!(a <= 3000 && b <= 3000);
            assert!(a.abs_diff(b) <= (high - low + 100) as u64);
            return;
        }
        match (actual, expected) {
            (Value::Object(a), Value::Object(b)) => {
                assert_eq!(
                    a.keys().collect::<Vec<_>>(),
                    b.keys().collect::<Vec<_>>(),
                    "{path}"
                );
                for (key, value) in b {
                    self.report(&a[key], value, low, high, &format!("{path}/{key}"));
                }
            }
            (Value::Array(a), Value::Array(b)) => {
                assert_eq!(a.len(), b.len(), "{path}");
                for (index, (a, b)) in a.iter().zip(b).enumerate() {
                    self.report(a, b, low, high, &format!("{path}/{index}"));
                }
            }
            _ => assert_eq!(actual, expected, "complete report at {path}"),
        }
    }

    fn replay(&mut self) {
        let corpus = self.corpus;
        let mut previous = &corpus.rows[0].after;
        let mut seen = Vec::new();
        let rows = &corpus.rows[..corpus.sequential_rows];
        // Init is a real CLI operation. Its legacy-created ancillary files are
        // inert setup only; all group routes then see the original invalid markers.
        self.install(&Inventory::new(), &rows[1].before);
        for row in &rows[1..] {
            if seen.last() != Some(&row.scenario) {
                seen.push(row.scenario.clone());
            }
            self.install(previous, &row.before);
            previous = &row.after;
            // Endpoint fields in intentionally edited declarations retain integer
            // spelling/order. Never serialize the authority through Value.
            if let Some(entry) = row.before.get("w/state/groups.json") {
                if fs::read(self.authority()).unwrap() == self.raw(entry.blob.as_ref().unwrap()) {
                    fs::write(
                        self.authority(),
                        self.expected_raw(entry.blob.as_ref().unwrap()),
                    )
                    .unwrap();
                }
            }
            fs::set_permissions(
                self.socket(),
                fs::Permissions::from_mode(
                    if row.scenario == "invalid-endpoint-no-fallback-unsafe" {
                        0o660
                    } else {
                        0o600
                    },
                ),
            )
            .unwrap();
            self.epoch = now_ms();
            if row
                .before
                .get(&format!("w-h/private/{RUNTIME}.json"))
                .is_some_and(|entry| entry.kind == "file")
            {
                let entry = &row.before[&format!("w-h/private/{RUNTIME}.json")];
                let text = String::from_utf8(self.raw(entry.blob.as_ref().unwrap())).unwrap();
                let input = parse(text.as_bytes());
                let captured = input["sampled_at_ms"].as_i64().unwrap();
                assert!(
                    [
                        self.corpus.epoch_ms - 50,
                        self.corpus.epoch_ms - 4050,
                        self.corpus.epoch_ms + 5950
                    ]
                    .contains(&captured)
                );
                fs::write(
                    self.source(),
                    text.replace(
                        &captured.to_string(),
                        &(captured + self.epoch - self.corpus.epoch_ms).to_string(),
                    ),
                )
                .unwrap();
            }
            let cwd = self.root.join(relative(&row.cwd));
            let before = tree(&cwd);
            let start = self.records().len();
            let args: Vec<OsString> = row
                .argv
                .iter()
                .map(|arg| {
                    let raw = decode(arg);
                    match std::str::from_utf8(&raw) {
                        Ok(text) => OsString::from(self.bind_text(text)),
                        Err(_) => OsString::from_vec(raw),
                    }
                })
                .collect();
            let low = now_ms();
            let (code, stdout, stderr) = self.invoke(&args, &cwd);
            let high = now_ms();
            assert!(
                !stdout
                    .windows(8)
                    .chain(stderr.windows(8))
                    .any(|part| part == b"PRIVATE_"),
                "{} secret leak",
                row.id
            );
            let has_original_out = !self.blobs[&row.stdout].is_empty();
            let has_original_err = !self.blobs[&row.stderr].is_empty();
            let invalid = row.scenario.starts_with("invalid-prelock-")
                || row.scenario.starts_with("badargs-");
            if invalid {
                assert_ne!(row.code, 0);
                assert_ne!(code, 0, "{} invalid accepted", row.id);
                assert!(!has_original_out && has_original_err);
                assert!(stdout.is_empty() && !stderr.is_empty());
            } else {
                assert_eq!(
                    code,
                    row.code,
                    "{} {}: {}",
                    row.id,
                    row.scenario,
                    String::from_utf8_lossy(&stderr)
                );
                if !has_original_err {
                    assert!(stderr.is_empty(), "{} unexpected stderr", row.id);
                } else {
                    // The original driver compared no domain-error wording.
                    // Keep its complete historical stream, but preserve the
                    // native diagnostic presentation rather than invent goldens.
                    assert!(!stderr.is_empty(), "{} missing domain diagnostic", row.id);
                }
                *self
                    .routes
                    .entry(format!(
                        "{} {}",
                        args[0].to_str().unwrap(),
                        args[1].to_str().unwrap()
                    ))
                    .or_default() += 1;
            }
            let after = tree(&cwd);
            for (path, node) in &before {
                if ![
                    "state/groups.json",
                    "state/.workspace.lock",
                    "state/.group-publisher.lock",
                ]
                .contains(&path.to_str().unwrap())
                {
                    assert_eq!(after.get(path), Some(node), "{} protected {path:?}", row.id);
                }
            }
            assert!(after.keys().all(|path| {
                before.contains_key(path)
                    || [
                        "state/groups.json",
                        "state/.workspace.lock",
                        "state/.group-publisher.lock",
                    ]
                    .contains(&path.to_str().unwrap())
            }));
            if row.unchanged {
                assert_eq!(after, before, "{} no-rewrite/no-effects", row.id);
            }
            if let Some(entry) = row.after.get("w/state/groups.json") {
                let expected = parse(&self.blobs[entry.blob.as_ref().unwrap()]);
                let actual = self.state();
                let prior = row
                    .before
                    .get("w/state/groups.json")
                    .map(|entry| parse(&self.blobs[entry.blob.as_ref().unwrap()]));
                self.metadata(&expected, &actual, prior.as_ref(), low, high);
                assert_eq!(
                    fs::read(self.authority()).unwrap(),
                    self.expected_raw(entry.blob.as_ref().unwrap()),
                    "{} exact authority bytes",
                    row.id
                );
                assert_eq!(
                    fs::metadata(self.authority()).unwrap().mode() & 0o777,
                    0o600
                );
            }
            let mut revisions = BTreeMap::new();
            for (token, identity) in &row.revision_protocols {
                assert!(
                    token.ends_with(&sha(&[
                        b"coven.groups.content:v1\0".as_slice(),
                        &self.blobs[identity]
                    ]
                    .concat()))
                );
                let protocol = self.expected_raw(identity);
                let content = parse(&protocol);
                let bound = format!(
                    "groups-v1:{}:{}:{}",
                    content["workspace_id"].as_str().unwrap(),
                    content["content_revision"],
                    sha(&[b"coven.groups.content:v1\0".as_slice(), &protocol].concat())
                );
                revisions.insert(self.bind_text(token), bound);
            }
            if !invalid && has_original_out {
                let mut expected = String::from_utf8(self.expected_raw(&row.stdout)).unwrap();
                for (old, new) in revisions {
                    expected = expected.replace(&old, &new);
                }
                let mut expected = parse(expected.as_bytes());
                self.bind_report_file(&mut expected, row);
                bind_sample(&mut expected, self.epoch - self.corpus.epoch_ms);
                let actual = parse(&stdout);
                self.report(&actual, &expected, low, high, "");
                if args[0] == "group" && args[1] == "publish" {
                    summary(&actual);
                }
            } else if !invalid {
                assert!(
                    stdout.is_empty(),
                    "{} domain refusal emitted a report",
                    row.id
                );
            }
            let records = self.records();
            let actual = &records[start..];
            self.socket_calls += actual.len();
            assert_eq!(
                actual.len(),
                row.requests.len(),
                "{} full request count",
                row.id
            );
            let mut ids = BTreeSet::new();
            for (actual, expected) in actual.iter().zip(&row.requests) {
                assert_eq!(
                    actual
                        .as_object()
                        .unwrap()
                        .keys()
                        .map(String::as_str)
                        .collect::<Vec<_>>(),
                    ["id", "method", "params"]
                );
                let id = actual["id"].as_str().unwrap();
                assert!(!id.is_empty() && ids.insert(id));
                assert_eq!(actual["method"], expected["method"]);
                let mut expected = expected["params"].clone();
                if let Some(deadline) = expected.get_mut("valid_until_unix_ms") {
                    let old = deadline.as_i64().unwrap();
                    assert!(self.corpus.epoch_ms - 50 < old && old <= self.corpus.epoch_ms + 2950);
                    let sample = parse(&fs::read(self.source()).unwrap())["sampled_at_ms"]
                        .as_i64()
                        .unwrap();
                    let emitted = actual["params"]["valid_until_unix_ms"].as_i64().unwrap();
                    assert!(sample < emitted && emitted <= sample + 3000);
                    // The frozen reference and native receipt occur in different
                    // clock intervals. Bind only this approved deadline slot to
                    // the independently measured interval plus its 1 ms floor;
                    // never extend the captured source-expiry ceiling.
                    assert!((sample + 3000).abs_diff(emitted) <= (high - low + 1) as u64);
                    *deadline = json!(sample + 3000);
                    assert_eq!(
                        actual["params"]
                            .as_object()
                            .unwrap()
                            .keys()
                            .collect::<Vec<_>>(),
                        expected.as_object().unwrap().keys().collect::<Vec<_>>()
                    );
                    for (key, value) in expected.as_object().unwrap() {
                        if key != "valid_until_unix_ms" {
                            assert_eq!(actual["params"][key], *value);
                        }
                    }
                } else {
                    assert_eq!(actual["params"], expected, "{} complete request", row.id);
                }
            }
        }
        assert_eq!(seen, manifest());
        assert_eq!(self.routes, self.corpus.sequential_routes);
        assert_eq!(self.socket_calls, 113);
        assert_eq!(self.records().len(), self.socket_calls);
    }

    fn bind_report_file(&self, expected: &mut Value, row: &Row) {
        if let Some(file) = expected.get_mut("file").and_then(Value::as_object_mut) {
            if !file["inode"].is_null() {
                let selected = file["selected_path"].as_str().unwrap();
                assert_eq!(selected, self.source().to_str().unwrap());
                let captured = &row.file_stats[&format!("w-h/private/{RUNTIME}.json")];
                let original = parse(&self.blobs[&row.stdout]);
                assert_eq!(original["file"]["inode"].as_u64().unwrap(), captured.inode);
                assert_eq!(
                    original["file"]["device"].as_u64().unwrap(),
                    captured.device
                );
                let meta = fs::metadata(self.source()).unwrap();
                file.insert("inode".into(), json!(meta.ino()));
                file.insert("device".into(), json!(meta.dev()));
            }
        }
    }
}

fn bind_sample(value: &mut Value, delta: i64) {
    match value {
        Value::Object(object) => {
            for (key, value) in object {
                if key == "sampled_at_ms" {
                    *value = json!(value.as_i64().unwrap() + delta);
                } else {
                    bind_sample(value, delta);
                }
            }
        }
        Value::Array(array) => {
            for value in array {
                bind_sample(value, delta);
            }
        }
        _ => (),
    }
}

fn summary(report: &Value) {
    let n = |key| report[key].as_u64().unwrap();
    assert_eq!(
        n("acknowledged") + n("rejected") + n("unsent") + n("uncertain"),
        n("reservation_attempted_targets")
    );
    assert_eq!(
        n("reserved_targets") + n("reservation_uncertain"),
        n("reservation_attempted_targets")
    );
}

pub fn run(binary: &Path) {
    // An uncounted, isolated guard: no workspace, provider or socket traffic.
    let mut command = Command::new(std::env::current_exe().unwrap());
    command.env_clear().args([
        "--exact",
        "integration_observation_group_pipe_probe",
        "--ignored",
        "--nocapture",
    ]);
    let mut guard = OwnedChild::spawn(&mut command);
    let result = guard.finish(Duration::from_secs(5));
    assert_eq!(
        result.0,
        0,
        "pipe completion guard: {}",
        String::from_utf8_lossy(&result.2)
    );
    assert_eq!(sha(PROOF), PROOF_SHA);
    let proof: Value = serde_json::from_slice(PROOF).unwrap();
    assert_eq!(proof["corpus_sha256"], sha(CORPUS));
    let corpus: Corpus = serde_json::from_slice(CORPUS).unwrap();
    assert_eq!(corpus.schema_version, 1);
    assert_eq!(corpus.historical_commit, PIN);
    assert_eq!(corpus.sequential_cases, manifest());
    let mut all = manifest();
    all.extend(
        [
            "native-SIGINT-summary-130-no-exit-clear",
            "native-lease-writer-availability-during-snapshot-IO",
            "native-lease-writer-availability-during-annotate-IO",
            "native-live-horizon-same-evidence-loss-unknown-replay",
        ]
        .map(str::to_owned),
    );
    assert_eq!(corpus.cases, all);
    assert_eq!(proof["scenario_ids"], json!(all));
    assert_eq!(corpus.rows.len(), 108);
    assert_eq!(corpus.sequential_rows, 103);
    assert_eq!(corpus.sequential_requests, 113);
    assert_eq!(corpus.processes.len(), 4);
    assert_eq!(proof["cli_invocations"], 112);
    assert_eq!(proof["socket_requests"], corpus.socket_requests);
    assert_eq!(corpus.owner_gates.len(), 5);
    assert_eq!(corpus.source_sha256.len(), 417);
    assert_eq!(
        corpus
            .source_sha256
            .iter()
            .filter(|(name, _)| name.starts_with("runner/"))
            .count(),
        25
    );
    assert_eq!(json!(corpus.source_sha256), proof["source_sha256"]);
    assert_eq!(proof["repeat_capture_equal"], true);
    assert_eq!(proof["business_logic_patches"], json!([]));
    assert_eq!(
        proof["interpreter_flags"],
        json!({"isolated": true, "bytecode": false})
    );
    let raw_corpus: Value = serde_json::from_slice(CORPUS).unwrap();
    for (index, row) in corpus.rows.iter().enumerate() {
        assert_eq!(row.id, format!("group-{index:03}"));
        let mut raw = serde_json::to_vec(&raw_corpus["rows"][index]).unwrap();
        // The capture's row hash is ASCII JSON; embedded non-ASCII is escaped.
        raw = ascii_json(std::str::from_utf8(&raw).unwrap()).into_bytes();
        raw.push(b'\n');
        assert_eq!(sha(&raw), proof["row_sha256"][index]);
    }
    let mut blobs = BTreeMap::new();
    for (identity, recipe) in &corpus.blobs {
        assert!(recipe.length <= 2 * 1024 * 1024);
        let mut raw = Vec::new();
        for part in &recipe.parts {
            match part {
                Part::Literal { literal } => raw.extend(decode(literal)),
                Part::Repeat { byte, count } => {
                    assert!(*count <= recipe.length);
                    raw.extend(std::iter::repeat_n(*byte, *count));
                }
            }
        }
        assert_eq!(raw.len(), recipe.length);
        assert_eq!(sha(&raw), *identity);
        blobs.insert(identity.clone(), raw);
    }
    let run = Run::new();
    let root = run.path().to_owned();
    fs::create_dir(root.join("tmp")).unwrap();
    fs::create_dir(root.join("bin")).unwrap();
    symlink(binary, root.join("bin/coven")).unwrap();
    let mut driver = Driver {
        binary,
        root: root.clone(),
        home: root.join("w-h"),
        corpus: &corpus,
        blobs,
        bindings: BTreeMap::new(),
        epoch: 0,
        cli_calls: 0,
        socket_calls: 0,
        routes: BTreeMap::new(),
    };
    driver.install(&Inventory::new(), &corpus.rows[0].before);
    let mut command = driver.command(&std::env::current_exe().unwrap(), &root);
    command.args([
        "--exact",
        "integration_observation_group_peer",
        "--ignored",
        "--nocapture",
    ]);
    let mut peer = OwnedChild::spawn(&mut command);
    driver.wait(
        4,
        "peer-startup integration_observation_group_peer ready marker",
        &mut peer,
        || driver.home.join("peer/ready").exists(),
    );
    assert!(
        peer.child.try_wait().unwrap().is_none(),
        "private Rust peer exited"
    );
    let meta = fs::metadata(driver.socket()).unwrap();
    assert!(meta.file_type().is_socket());
    assert_eq!(meta.mode() & 0o777, 0o600);
    assert_eq!(meta.uid(), unsafe { libc::getuid() });
    assert!(corpus.endpoint.uid.is_some());
    let workspace = root.join("w");
    let init = driver.invoke(
        &[
            "init".into(),
            workspace.clone().into(),
            "--name".into(),
            "Group fixture".into(),
            "--blank".into(),
        ],
        &workspace,
    );
    assert_eq!(
        init.0,
        0,
        "native init: {}",
        String::from_utf8_lossy(&init.2)
    );
    driver.replay();
    assert_eq!(driver.cli_calls, 103);
    // Original setup restores declarations and safe socket permissions after its
    // last invalid-endpoint guard, before the real concurrency workflows.
    driver.install(&corpus.rows[102].after, &corpus.sequential_final);
    fs::set_permissions(driver.socket(), fs::Permissions::from_mode(0o600)).unwrap();
    concurrency(&mut driver);
    let native_requests = driver.socket_calls;
    drop(peer);
    drop(driver);
    drop(run);
    println!(
        "native group observation: 79 original scenarios; 112 native CLI calls, {native_requests} native requests; 103 sequential CLI checks/113 captured requests; 4 real process scenarios; all 10 routes"
    );
}

fn ascii_json(text: &str) -> String {
    let mut output = String::new();
    for character in text.chars() {
        if character.is_ascii() {
            output.push(character);
        } else {
            for unit in character.encode_utf16(&mut [0; 2]) {
                output.push_str(&format!("\\u{unit:04x}"));
            }
        }
    }
    output
}

fn concurrency(driver: &mut Driver<'_>) {
    fn os_lock(path: &Path, blocked: bool) -> fs::File {
        let file = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(path)
            .unwrap();
        let result = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        if blocked {
            assert_eq!(
                result, -1,
                "independent OS contender unexpectedly acquired publisher lease"
            );
            let code = std::io::Error::last_os_error().raw_os_error().unwrap();
            assert!(code == libc::EWOULDBLOCK || code == libc::EAGAIN);
        } else {
            assert_eq!(result, 0, "independent OS lock acquisition failed");
        }
        file
    }
    fn start(driver: &mut Driver<'_>, live: bool) -> OwnedChild {
        driver.cli_calls += 1;
        let workspace = driver.root.join("w");
        let mut command = driver.command(driver.binary, &workspace);
        command
            .args(["group", "publish"])
            .arg(workspace)
            .args(["team", "--socket"])
            .arg(driver.socket())
            .args([
                "--source",
                "coven",
                "--duration",
                if live { "9" } else { "10" },
            ]);
        if live {
            command.arg("--live");
        }
        command.arg("--json");
        OwnedChild::spawn(&mut command)
    }
    fn reference_call(driver: &mut Driver<'_>, index: usize) -> Value {
        let corpus = driver.corpus;
        let row = &corpus.rows[index];
        let args: Vec<OsString> = row
            .argv
            .iter()
            .map(|arg| OsString::from(driver.bind_text(std::str::from_utf8(&decode(arg)).unwrap())))
            .collect();
        let cwd = driver.root.join(relative(&row.cwd));
        let tree_before = tree(&cwd);
        let before = fs::read(driver.authority()).unwrap();
        let low = now_ms();
        let (code, stdout, stderr) = driver.invoke(&args, &cwd);
        let high = now_ms();
        assert_eq!(code, row.code, "concurrent {}", row.id);
        assert_eq!(stderr, driver.blobs[&row.stderr]);
        if args[1] == "publish" {
            assert_eq!(
                tree(&cwd),
                tree_before,
                "busy publisher must not mutate or connect"
            );
        }
        let tree_after = tree(&cwd);
        for (path, node) in &tree_before {
            if ![
                "state/groups.json",
                "state/.workspace.lock",
                "state/.group-publisher.lock",
            ]
            .contains(&path.to_str().unwrap())
            {
                assert_eq!(
                    tree_after.get(path),
                    Some(node),
                    "concurrent protected {path:?}"
                );
            }
        }
        assert!(tree_after.keys().all(|path| {
            tree_before.contains_key(path)
                || [
                    "state/groups.json",
                    "state/.workspace.lock",
                    "state/.group-publisher.lock",
                ]
                .contains(&path.to_str().unwrap())
        }));
        let actual = parse(&stdout);
        if let Some(entry) = row.after.get("w/state/groups.json") {
            let expected = parse(&driver.blobs[entry.blob.as_ref().unwrap()]);
            driver.metadata(&expected, &driver.state(), Some(&parse(&before)), low, high);
            assert_eq!(
                fs::read(driver.authority()).unwrap(),
                driver.expected_raw(entry.blob.as_ref().unwrap()),
                "concurrent exact authority {}",
                row.id
            );
        }
        let mut expected = String::from_utf8(driver.expected_raw(&row.stdout)).unwrap();
        for (token, protocol) in &row.revision_protocols {
            let raw = driver.expected_raw(protocol);
            let content = parse(&raw);
            let bound = format!(
                "groups-v1:{}:{}:{}",
                content["workspace_id"].as_str().unwrap(),
                content["content_revision"],
                sha(&[b"coven.groups.content:v1\0".as_slice(), &raw].concat())
            );
            expected = expected.replace(&driver.bind_text(token), &bound);
        }
        driver.report(&actual, &parse(expected.as_bytes()), low, high, "");
        *driver
            .routes
            .entry(format!("group {}", args[1].to_str().unwrap()))
            .or_default() += 1;
        actual
    }
    fn finish(driver: &mut Driver<'_>, child: &mut OwnedChild, index: usize) -> Value {
        let corpus = driver.corpus;
        let reference = &corpus.processes[index];
        assert_eq!(reference.scenario, corpus.cases[75 + index]);
        assert_eq!(reference.argv[0], "group");
        assert_eq!(reference.argv[1], "publish");
        let (code, out, err) = child.finish(Duration::from_secs(if index == 3 { 5 } else { 4 }));
        assert_eq!(code, reference.code);
        assert_eq!(err, driver.blobs[&reference.stderr]);
        let actual = parse(&out);
        summary(&actual);
        let expected = parse(&driver.blobs[&reference.stdout]);
        assert_eq!(
            actual.as_object().unwrap().keys().collect::<Vec<_>>(),
            expected.as_object().unwrap().keys().collect::<Vec<_>>()
        );
        if index == 3 {
            // a6ab8bf tests/_group_observation_parity.py concurrency().finish
            // and this live scenario assert counters/frames, not diagnostics or
            // whole-report parity. The capture fixes wall time while monotonic
            // time advances: replay can reach an expired retained lease there,
            // but a running wall clock can reject the same sample as stale first.
            // Keep the captured report intact; allow exactly these two ordered
            // arrays, and compare every other field without normalizing actual.
            assert_eq!(
                reference.scenario,
                "native-live-horizon-same-evidence-loss-unknown-replay"
            );
            assert_eq!(
                expected["diagnostics"],
                json!(["live_source_unknown", "live_source_expired"])
            );
            let mut stale_before_lease = expected.clone();
            stale_before_lease["diagnostics"] = json!(["live_source_unknown"]);
            assert!(
                actual == expected || actual == stale_before_lease,
                "complete live process report outside original timing branches: {actual}"
            );
        } else {
            assert_eq!(actual, expected, "complete historical process report");
        }
        *driver.routes.entry("group publish".into()).or_default() += 1;
        actual
    }
    fn writes(driver: &Driver<'_>, start: usize) -> Vec<Value> {
        driver.records()[start..]
            .iter()
            .filter(|row| row["method"] == "pane.annotate")
            .map(|row| row["params"].clone())
            .collect()
    }
    fn heartbeat(driver: &Driver<'_>, unknown: bool) -> Value {
        // Exactly the original heartbeat constructor captured before native init.
        let entry = &driver.corpus.rows[0].before[&format!("w-h/private/{RUNTIME}.json")];
        let mut value = parse(&driver.blobs[entry.blob.as_ref().unwrap()]);
        value["sampled_at_ms"] = json!(now_ms() - 50);
        if unknown {
            value["instances"][0]["sessions"][0]["activity"] = json!("unknown");
        }
        fs::write(driver.source(), wire(&value)).unwrap();
        fs::set_permissions(driver.source(), fs::Permissions::from_mode(0o600)).unwrap();
        value
    }

    let start_at = driver.records().len();
    let mut child = start(driver, false);
    driver.wait(
        4,
        "native-SIGINT-summary-130-no-exit-clear: first annotation",
        &mut child,
        || !writes(driver, start_at).is_empty(),
    );
    child.signal(libc::SIGINT);
    // Wait/reap before reading the complete log. Only admitted annotations, never
    // an empty exit-time clear, may remain after cancellation.
    let (code, out, err) = child.finish(Duration::from_secs(4));
    let report = parse(&out);
    assert_eq!(code, 130);
    assert!(err.is_empty());
    summary(&report);
    drop(os_lock(
        &driver.root.join("w/state/.group-publisher.lock"),
        false,
    ));
    assert_eq!(report["outcome"], "interrupted");
    let rows = driver.records()[start_at..].to_vec();
    driver.socket_calls += rows.len();
    for row in &rows {
        if row["method"] == "pane.annotate" {
            assert!(
                row["params"]["text"]
                    .as_str()
                    .is_some_and(|value| !value.is_empty())
            );
        }
    }
    // The same complete-profile check as finish(), after the child has been reaped.
    check_interrupted(driver, 0, &report, &rows);
    *driver.routes.entry("group publish".into()).or_default() += 1;

    for (phase, index, reference_index) in [("snapshot", 1, 103), ("annotate", 2, 105)] {
        let gate = driver.home.join(format!("peer/hold-{phase}"));
        fs::write(&gate, b"hold").unwrap();
        let start_at = driver.records().len();
        let raw = fs::read(driver.authority()).unwrap();
        let mut child = start(driver, false);
        let method = if phase == "snapshot" {
            "session.snapshot"
        } else {
            "pane.annotate"
        };
        driver.wait(
            4,
            &format!("native-lease-writer-availability-during-{phase}-IO: {method}"),
            &mut child,
            || {
                driver.records()[start_at..]
                    .iter()
                    .any(|row| row["method"] == method)
            },
        );
        let lease_path = driver.root.join("w/state/.group-publisher.lock");
        let lease = os_lock(&lease_path, true);
        // A libc contender independently qualifies both the held publisher lease
        // and the available declaration lock, not production locking on both sides.
        drop(os_lock(&driver.root.join("w/state/.workspace.lock"), false));
        let requests = driver.records().len();
        let busy = reference_call(driver, reference_index);
        assert_eq!(busy["diagnostics"], json!(["publisher_busy"]));
        assert_eq!(driver.records().len(), requests);
        reference_call(driver, reference_index + 1);
        assert_eq!(
            driver.records().len(),
            requests,
            "declaration writer must not query the socket"
        );
        let edited = fs::read(driver.authority()).unwrap();
        fs::remove_file(&gate).unwrap();
        if phase == "annotate" {
            child.signal(libc::SIGINT);
        }
        // Child completion is bounded; collect all rows only after wait/reap.
        let report = if phase == "snapshot" {
            finish(driver, &mut child, index)
        } else {
            let (code, out, err) = child.finish(Duration::from_secs(4));
            assert_eq!(code, 130);
            assert!(err.is_empty());
            let actual = parse(&out);
            summary(&actual);
            let rows = driver.records()[start_at..].to_vec();
            check_interrupted(driver, index, &actual, &rows);
            *driver.routes.entry("group publish".into()).or_default() += 1;
            actual
        };
        driver.socket_calls += driver.records().len() - start_at;
        assert_eq!(
            lease.metadata().unwrap().ino(),
            fs::metadata(&lease_path).unwrap().ino()
        );
        assert_eq!(
            unsafe { libc::flock(lease.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) },
            0,
            "publisher child was not reaped/released"
        );
        drop(lease);
        assert_eq!(
            fs::read(driver.authority()).unwrap(),
            edited,
            "publication after edit may not rewrite declarations"
        );
        if phase == "snapshot" {
            assert_eq!(
                driver.state()["publication_counters"],
                parse(&raw)["publication_counters"]
            );
            let rows = driver.records()[start_at..].to_vec();
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0]["method"], "session.snapshot");
            assert_eq!(rows[0]["params"], json!({}));
            let historical = &driver.corpus.cas_reserve_race;
            assert_eq!(report, historical["python"]["summary"]);
            assert_eq!(
                historical["native"]["summary"],
                historical["python"]["summary"]
            );
            assert_eq!(report["outcome"], "uncertain");
            assert_eq!(report["diagnostics"], json!(["reservation_failed"]));
            for (key, expected) in [
                ("reservation_attempts", 1),
                ("reservation_attempted_targets", 2),
                ("reserved_targets", 0),
                ("reservation_uncertain", 2),
                ("cycles", 0),
                ("completed_cycles", 0),
                ("acknowledged", 0),
                ("rejected", 0),
                ("unsent", 2),
                ("uncertain", 0),
            ] {
                assert_eq!(report[key], expected);
            }
        } else {
            assert_eq!(report["reserved_targets"], 2);
            assert!(
                report["acknowledged"].as_u64().unwrap() + report["uncertain"].as_u64().unwrap()
                    >= 1
            );
        }
    }

    let mut snapshot = parse(&fs::read(driver.home.join("peer/snapshot.json")).unwrap());
    snapshot["annotations"]["valid_until_unix_ms"] = json!(true);
    fs::write(driver.home.join("peer/snapshot.json"), wire(&snapshot)).unwrap();
    let original = heartbeat(driver, false);
    reference_call(driver, 107);
    let start_at = driver.records().len();
    let mut child = start(driver, true);
    driver.wait(
        4,
        "native-live-horizon-same-evidence-loss-unknown-replay: four annotations",
        &mut child,
        || writes(driver, start_at).len() >= 4,
    );
    let busy: Vec<_> = writes(driver, start_at)
        .into_iter()
        .filter(|params| params["expected_terminal_id"] == "terminal-1")
        .collect();
    assert_eq!(busy.len(), 2);
    let sample = original["sampled_at_ms"].as_i64().unwrap();
    for params in &busy {
        assert!(
            params["text"]
                .as_str()
                .unwrap()
                .ends_with("legacy runner busy")
        );
        assert_eq!(params["ttl_ms"], 3000);
        let deadline = params["valid_until_unix_ms"].as_i64().unwrap();
        assert!(sample < deadline && deadline <= sample + 3000);
    }
    assert!(
        busy[1]["valid_until_unix_ms"].as_i64().unwrap()
            <= busy[0]["valid_until_unix_ms"].as_i64().unwrap()
    );
    fs::remove_file(driver.source()).unwrap();
    driver.wait(
        4,
        "native-live-horizon-same-evidence-loss-unknown-replay: six annotations after loss",
        &mut child,
        || writes(driver, start_at).len() >= 6,
    );
    let mut unknown = heartbeat(driver, true);
    unknown["sequence"] = json!(2);
    fs::write(driver.source(), wire(&unknown)).unwrap();
    driver.wait(
        4,
        "native-live-horizon-same-evidence-loss-unknown-replay: eight annotations after unknown",
        &mut child,
        || writes(driver, start_at).len() >= 8,
    );
    fs::write(driver.source(), wire(&original)).unwrap();
    assert!(
        now_ms() >= sample + 3000,
        "live replay must occur after the literal original source lifetime"
    );
    let report = finish(driver, &mut child, 3);
    assert_eq!(report["completed_cycles"], 5);
    assert_eq!(report["acknowledged"], 10);
    let frames = writes(driver, start_at);
    driver.socket_calls += driver.records().len() - start_at;
    assert_eq!(frames.len(), 10);
    for params in &frames[4..] {
        assert_eq!(params["text"], "Review Team \u{b7} Reviewer");
        assert_eq!(params["ttl_ms"], 6000);
        assert!(params.get("valid_until_unix_ms").is_none());
    }
    for terminal in ["terminal-1", "terminal-2"] {
        let revisions: Vec<_> = frames
            .iter()
            .filter(|params| params["expected_terminal_id"] == terminal)
            .map(|params| params["revision"].as_u64().unwrap())
            .collect();
        assert_eq!(
            revisions,
            (revisions[0]..revisions[0] + 5).collect::<Vec<_>>()
        );
        assert_eq!(
            driver.state()["publication_counters"][0]["watermarks"][terminal],
            revisions[4]
        );
    }
    assert_eq!(driver.cli_calls, 112);
    assert_eq!(driver.routes, driver.corpus.route_calls);
    assert_eq!(driver.routes.len(), 10);
    let records = driver.records();
    let mut correlations = BTreeSet::new();
    for row in &records {
        assert_eq!(
            row.as_object()
                .unwrap()
                .keys()
                .map(String::as_str)
                .collect::<Vec<_>>(),
            ["id", "method", "params"]
        );
        let id = row["id"].as_str().unwrap();
        assert!(!id.is_empty() && correlations.insert(id));
    }
    assert_eq!(
        driver.records().len(),
        driver.socket_calls,
        "all native requests counted, with no historical CAS replay"
    );
    // Independent captured frame payloads retain every key and terminal order.
    let expected_frames: Vec<_> = driver.corpus.processes[3]
        .requests
        .iter()
        .filter(|row| row["method"] == "pane.annotate")
        .collect();
    assert_eq!(expected_frames.len(), 10);
    assert_eq!(
        records[start_at..].len(),
        driver.corpus.processes[3].requests.len()
    );
    for (actual, expected) in records[start_at..]
        .iter()
        .zip(&driver.corpus.processes[3].requests)
    {
        assert_eq!(actual["method"], expected["method"]);
        if actual["method"] == "session.snapshot" {
            assert_eq!(actual["params"], expected["params"]);
        }
    }
    for (actual, expected) in frames.iter().zip(expected_frames) {
        let expected = &expected["params"];
        assert_eq!(
            actual.as_object().unwrap().keys().collect::<Vec<_>>(),
            expected.as_object().unwrap().keys().collect::<Vec<_>>()
        );
        for (key, expected) in expected.as_object().unwrap() {
            if key == "valid_until_unix_ms" {
                let captured = expected.as_i64().unwrap();
                assert!(
                    driver.corpus.epoch_ms - 50 < captured
                        && captured <= driver.corpus.epoch_ms + 2950
                );
                let emitted = actual[key].as_i64().unwrap();
                assert!(sample < emitted && emitted <= sample + 3000);
            } else {
                assert_eq!(actual[key], *expected);
            }
        }
    }
    assert!(!driver.corpus.r#final.is_empty());
}

fn check_interrupted(driver: &Driver<'_>, index: usize, actual: &Value, rows: &[Value]) {
    let reference = &driver.corpus.processes[index];
    assert_eq!(reference.code, 130);
    assert_eq!(reference.scenario, driver.corpus.cases[75 + index]);
    let captured = parse(&driver.blobs[&reference.stdout]);
    let captured_state =
        &driver.corpus.rows[if index == 0 { 103 } else { 105 }].before["w/state/groups.json"];
    let state = parse(&driver.blobs[captured_state.blob.as_ref().unwrap()]);
    let watermarks = &state["publication_counters"][0]["watermarks"];
    let expected_params = |position: usize| {
        json!({
            "pane_id": format!("w1:p{position}"), "expected_terminal_id": format!("terminal-{position}"),
            "annotation_epoch": "epoch-1", "source": "coven",
            "revision": watermarks[format!("terminal-{position}")],
            "text": "Review Team \u{b7} Reviewer", "ttl_ms": 6000,
        })
    };
    for source in [rows, reference.requests.as_slice()] {
        assert_eq!(source[0]["method"], "session.snapshot");
        assert_eq!(source[0]["params"], json!({}));
        assert!((2..=3).contains(&source.len()));
        for (position, row) in source[1..].iter().enumerate() {
            assert_eq!(row["method"], "pane.annotate");
            assert_eq!(row["params"], expected_params(position + 1));
        }
    }
    let writes = rows
        .iter()
        .filter(|row| row["method"] == "pane.annotate")
        .count() as u64;
    assert!((1..=2).contains(&writes));
    let mut alternatives = Vec::new();
    for uncertain in 0..=1u64 {
        let mut expected = captured.clone();
        for (key, value) in [
            ("cycles", 1),
            ("completed_cycles", u64::from(writes == 2 && uncertain == 0)),
            ("reservation_attempts", 1),
            ("reservation_attempted_targets", 2),
            ("reserved_targets", 2),
            ("reservation_uncertain", 0),
            ("acknowledged", writes - uncertain),
            ("rejected", 0),
            ("unsent", 2 - writes),
            ("uncertain", uncertain),
        ] {
            expected[key] = json!(value);
        }
        alternatives.push(expected);
    }
    assert!(
        alternatives.contains(actual),
        "complete interrupted report: {actual}"
    );
}
