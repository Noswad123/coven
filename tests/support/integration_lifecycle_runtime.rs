//! Native runtime workflows against independent, pinned historical protocol data.
//! Expected digests are rebuilt from captured Python bytes, not native encoders.
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::Deserialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{Read, Write},
    os::{
        fd::AsRawFd,
        unix::{
            fs::{MetadataExt, PermissionsExt},
            process::CommandExt,
        },
    },
    path::{Path, PathBuf},
    process::{Child, Command, Output, Stdio},
    time::{Duration, Instant},
};

const MANIFEST: [&str; 16] = [
    "fresh-tmux",
    "legacy-tmux",
    "legacy-caller-path-tmux",
    "frozen-path-tmux",
    "fresh-herdr",
    "legacy-herdr",
    "legacy-caller-path-herdr",
    "frozen-path-herdr",
    "raw-tampered-inputs",
    "failure-query",
    "failure-present",
    "failure-partial",
    "unknown-acknowledgement",
    "conditional-submit-race",
    "activation-drains-admitted-legacy",
    "invalid-arguments-no-effects",
];
const CONTROL: &str = "state/runtime-launch-control.json";
const RECORDS: &str = "runtime-fixture-calls.jsonl";
const CALL_COUNTS: [usize; 16] = [16, 15, 6, 10, 16, 17, 6, 10, 9, 10, 10, 12, 14, 11, 5, 9];
type Tree = BTreeMap<String, String>;

fn sha(raw: &[u8]) -> String {
    format!("{:x}", Sha256::digest(raw))
}

#[derive(Deserialize)]
struct Scenario {
    name: String,
    calls: Vec<usize>,
}
#[derive(Deserialize)]
struct Call {
    id: usize,
    scenario: String,
    args: Vec<String>,
    root: String,
    home: String,
    caller: String,
    env: BTreeMap<String, String>,
    stdin: Option<String>,
    input: Tree,
    home_input: Tree,
    output: Tree,
    home_output: Tree,
    location: BTreeMap<String, u64>,
    code: i32,
    stdout: String,
    native_stdout: Option<String>,
    stderr: String,
}
#[derive(Deserialize)]
struct Recipe {
    kind: String,
    blob: String,
    domain: String,
    name: Option<String>,
}
#[derive(Deserialize)]
struct Corpus {
    schema_version: u32,
    historical_commit: String,
    scenarios: Vec<Scenario>,
    calls: Vec<Call>,
    blobs: BTreeMap<String, String>,
    recipes: BTreeMap<String, Recipe>,
    historical_failures: Vec<Value>,
    routes: BTreeMap<String, usize>,
    inherited_fd_cli_calls: usize,
    fd_probe_self_checks: usize,
}

/// Own a process group so unwinding never leaves a blocked backend or CLI alive.
struct Running {
    child: Option<Child>,
    group: i32,
}
impl Running {
    fn spawn(mut command: Command, input: Option<&[u8]>) -> Self {
        command
            .process_group(0)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .stdin(if input.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            });
        let mut child = command.spawn().unwrap();
        if let Some(input) = input {
            child.stdin.take().unwrap().write_all(input).unwrap();
        }
        let group = child.id() as i32;
        Self {
            child: Some(child),
            group,
        }
    }
    fn pending(&mut self) -> bool {
        self.child.as_mut().unwrap().try_wait().unwrap().is_none()
    }
    fn finish(self) -> Output {
        self.finish_before(Duration::from_secs(85))
            .expect("runtime CLI/drain deadline")
    }
    fn finish_before(mut self, timeout: Duration) -> std::io::Result<Output> {
        let deadline = Instant::now() + timeout;
        let child = self.child.as_mut().unwrap();
        let stdout = child.stdout.take().unwrap();
        let stderr = child.stderr.take().unwrap();
        for fd in [stdout.as_raw_fd(), stderr.as_raw_fd()] {
            let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
            assert!(flags >= 0);
            assert_eq!(
                unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) },
                0
            );
        }
        let mut pipes: [Box<dyn Read>; 2] = [Box::new(stdout), Box::new(stderr)];
        // No reader thread can outlive the deadline, including when an escaped
        // descendant retains a pipe after the group leader has been reaped.
        let mut data = [Vec::new(), Vec::new()];
        let mut eof = [false, false];
        let mut status = None;
        loop {
            for index in 0..2 {
                if eof[index] {
                    continue;
                }
                let mut buffer = [0; 16384];
                loop {
                    if Instant::now() >= deadline {
                        self.kill();
                        return Err(std::io::Error::new(
                            std::io::ErrorKind::TimedOut,
                            "runtime CLI/drain deadline",
                        ));
                    }
                    match pipes[index].read(&mut buffer) {
                        Ok(0) => {
                            eof[index] = true;
                            break;
                        }
                        Ok(length) => data[index].extend_from_slice(&buffer[..length]),
                        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => break,
                        Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                        Err(error) => return Err(error),
                    }
                }
            }
            if status.is_none() {
                status = self.child.as_mut().unwrap().try_wait()?;
            }
            if let ([true, true], Some(status)) = (eof, status) {
                self.kill();
                let [stdout, stderr] = data;
                return Ok(Output {
                    status,
                    stdout,
                    stderr,
                });
            }
            if Instant::now() >= deadline {
                self.kill();
                return Err(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "runtime CLI/drain deadline",
                ));
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    }
    fn kill(&mut self) {
        if let Some(mut child) = self.child.take() {
            unsafe {
                libc::kill(-self.group, libc::SIGKILL);
            }
            child.wait().unwrap();
            // Normally the CLI reaps its own children. An isolated subreaper
            // probe also adopts/reaps descendants after the leader exits.
            let deadline = Instant::now() + Duration::from_secs(2);
            loop {
                assert!(
                    Instant::now() < deadline,
                    "owned descendants failed to reap"
                );
                let result =
                    unsafe { libc::waitpid(-self.group, std::ptr::null_mut(), libc::WNOHANG) };
                if result < 0 {
                    if std::io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
                        continue;
                    }
                    assert_eq!(
                        std::io::Error::last_os_error().raw_os_error(),
                        Some(libc::ECHILD)
                    );
                    break;
                }
                if result == 0 {
                    assert!(
                        Instant::now() < deadline,
                        "owned descendants failed to reap"
                    );
                    std::thread::sleep(Duration::from_millis(2));
                }
            }
        }
    }
}
impl Drop for Running {
    fn drop(&mut self) {
        self.kill();
    }
}

/// Isolated subreaper only: never change adoption semantics in the test parent.
#[cfg(target_os = "linux")]
pub fn process_drain_probe() {
    let role = std::env::var("COVEN_RUNTIME_PIPE_ROLE").expect("parent-selected pipe probe role");
    let command = |role: &str| {
        let mut command = Command::new(std::env::current_exe().unwrap());
        command
            .args([
                "--ignored",
                "--exact",
                "runtime_process_drain_probe",
                "--nocapture",
            ])
            .env("COVEN_RUNTIME_PIPE_ROLE", role);
        command
    };
    match role.as_str() {
        "holder" => std::thread::sleep(Duration::from_secs(60)),
        "leader" => {
            // This child must outlive the leader and be adopted by the isolated
            // subreaper. After fork, use only async-signal-safe calls until exit.
            let pid = unsafe { libc::fork() };
            assert!(pid >= 0, "{}", std::io::Error::last_os_error());
            if pid == 0 {
                unsafe {
                    libc::sleep(60);
                    libc::_exit(0);
                }
            }
            fs::write(
                std::env::var_os("COVEN_RUNTIME_PIPE_PID").unwrap(),
                pid.to_string(),
            )
            .unwrap();
            // Deliberately leave both inherited pipes open in the descendant.
        }
        "supervisor" => {
            assert_eq!(
                unsafe { libc::prctl(libc::PR_SET_CHILD_SUBREAPER, 1, 0, 0, 0) },
                0
            );
            let mut child = Running::spawn(command("leader"), None);
            let deadline = Instant::now() + Duration::from_secs(5);
            while child.pending() {
                assert!(Instant::now() < deadline, "pipe-holder leader did not exit");
                std::thread::sleep(Duration::from_millis(2));
            }
            let pid = fs::read_to_string(std::env::var_os("COVEN_RUNTIME_PIPE_PID").unwrap())
                .unwrap()
                .parse::<i32>()
                .unwrap();
            assert_eq!(
                unsafe { libc::kill(pid, 0) },
                0,
                "descendant must outlive reaped leader"
            );
            let started = Instant::now();
            let error = child
                .finish_before(Duration::from_millis(150))
                .expect_err("inherited pipes must prevent EOF despite leader exit");
            assert_eq!(error.kind(), std::io::ErrorKind::TimedOut);
            assert!(
                started.elapsed() < Duration::from_secs(3),
                "pipe drain exceeded bounded timeout/cleanup"
            );
            assert_eq!(
                unsafe { libc::waitpid(pid, std::ptr::null_mut(), libc::WNOHANG) },
                -1
            );
            assert_eq!(
                std::io::Error::last_os_error().raw_os_error(),
                Some(libc::ECHILD),
                "holder must already be reaped"
            );
            assert_eq!(unsafe { libc::kill(pid, 0) }, -1);
            assert_eq!(
                std::io::Error::last_os_error().raw_os_error(),
                Some(libc::ESRCH)
            );
        }
        _ => panic!("unknown pipe-holder probe role"),
    }
}

struct Fixture {
    // Dropped after every owned process has stopped.
    _temporary: tempfile::TempDir,
    suite: PathBuf,
    binary: PathBuf,
    backend: Vec<u8>,
    calls: usize,
    routes: BTreeMap<String, usize>,
}
impl Fixture {
    fn new() -> Self {
        let cache = std::env::var_os("XDG_CACHE_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").unwrap()).join(".cache"))
            .join("agent-test-runs")
            .canonicalize()
            .unwrap();
        assert!(!cache.starts_with("/tmp") && !cache.starts_with("/dev/shm"));
        #[cfg(target_os = "linux")]
        {
            use std::os::unix::ffi::OsStrExt;
            let path = std::ffi::CString::new(cache.as_os_str().as_bytes()).unwrap();
            let mut info = std::mem::MaybeUninit::<libc::statfs>::uninit();
            assert_eq!(unsafe { libc::statfs(path.as_ptr(), info.as_mut_ptr()) }, 0);
            let info = unsafe { info.assume_init() };
            assert_ne!(info.f_type, libc::TMPFS_MAGIC);
            assert!(info.f_bavail as u128 * info.f_bsize as u128 > 128 * 1024 * 1024);
        }
        let temporary = tempfile::Builder::new()
            .prefix("integration-runtime-native-")
            .tempdir_in(cache)
            .unwrap();
        let backend = temporary.path().join("backend");
        let compiled = Command::new("rustc")
            .args(["--edition=2024", "-O"])
            .arg(
                Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("tests/support/runtime_backend_fixture.rs"),
            )
            .arg("-o")
            .arg(&backend)
            .env("TMPDIR", temporary.path())
            .output()
            .unwrap();
        assert!(
            compiled.status.success(),
            "{}",
            String::from_utf8_lossy(&compiled.stderr)
        );
        let suite = temporary.path().join("suite");
        fs::create_dir(&suite).unwrap();
        fs::create_dir(suite.join("compiled-only-bin")).unwrap();
        for name in ["tmux", "herdr"] {
            fs::copy(&backend, suite.join("compiled-only-bin").join(name)).unwrap();
            fs::set_permissions(
                suite.join("compiled-only-bin").join(name),
                fs::Permissions::from_mode(0o755),
            )
            .unwrap();
            assert_eq!(
                fs::read(suite.join("compiled-only-bin").join(name)).unwrap(),
                fs::read(&backend).unwrap()
            );
        }
        let binary = PathBuf::from(env!("CARGO_BIN_EXE_coven"))
            .canonicalize()
            .unwrap();
        std::os::unix::fs::symlink(&binary, suite.join("compiled-only-bin/coven")).unwrap();
        for name in ["python", "python3", "oc", "opencode", "kit", "djinn"] {
            assert!(!suite.join("compiled-only-bin").join(name).exists());
        }
        let probe_home = suite.join("fd-probe-home");
        fs::create_dir(&probe_home).unwrap();
        fs::write(
            probe_home.join("runtime-fixture-control"),
            format!("workspace={}\n", suite.display()),
        )
        .unwrap();
        let low = fs::File::open("/dev/null").unwrap();
        let lowfd = low.as_raw_fd();
        assert!((3..1024).contains(&lowfd));
        let high = unsafe { libc::fcntl(lowfd, libc::F_DUPFD_CLOEXEC, 2048) };
        assert!((2048..4096).contains(&high));
        use std::os::fd::FromRawFd;
        let high_owned = unsafe { std::os::fd::OwnedFd::from_raw_fd(high) };
        let mut probe = Command::new(suite.join("compiled-only-bin/tmux"));
        probe
            .arg("list-panes")
            .current_dir(&suite)
            .env_clear()
            .env("HOME", &probe_home);
        unsafe {
            probe.pre_exec(move || {
                let _ = (&low, &high_owned);
                if libc::fcntl(lowfd, libc::F_SETFD, 0) < 0
                    || libc::fcntl(high, libc::F_SETFD, 0) < 0
                {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        assert!(Running::spawn(probe, None).finish().status.success());
        let observation = records(&probe_home);
        assert_eq!(observation.len(), 1);
        assert_eq!(
            observation[0]["inherited_fds"],
            serde_json::json!([lowfd, high])
        );
        assert_eq!(observation[0]["stdin_null"], true);
        Self {
            _temporary: temporary,
            suite,
            binary,
            backend: fs::read(&backend).unwrap(),
            calls: 0,
            routes: BTreeMap::new(),
        }
    }
    fn command(
        &mut self,
        caller: &Path,
        env: &BTreeMap<String, String>,
        args: &[String],
    ) -> Command {
        self.calls += 1;
        let route = if matches!(args[0].as_str(), "action" | "agent" | "checkpoint") {
            args[..2].join(" ")
        } else {
            args[0].clone()
        };
        *self.routes.entry(route).or_default() += 1;
        let low = fs::File::open("/dev/null").unwrap();
        let high = unsafe { libc::fcntl(low.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 2048) };
        assert!((2048..4096).contains(&high));
        let lowfd = low.as_raw_fd();
        let mut command = Command::new(&self.binary);
        command.args(args).current_dir(caller).env_clear().envs(env);
        // Both sentinels reach the CLI but must not reach its backend children.
        unsafe {
            command.pre_exec(move || {
                if libc::fcntl(lowfd, libc::F_SETFD, 0) < 0
                    || libc::fcntl(high, libc::F_SETFD, 0) < 0
                {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        // Command executes pre_exec only at spawn; keep owned descriptors alive
        // by moving them into the closure instead of closing them here.
        unsafe {
            command.pre_exec(move || {
                let _ = &low;
                Ok(())
            });
        }
        // The high sentinel is closed in the parent after spawn by OwnedFd.
        use std::os::fd::FromRawFd;
        let high = unsafe { std::os::fd::OwnedFd::from_raw_fd(high) };
        unsafe {
            command.pre_exec(move || {
                let _ = &high;
                Ok(())
            });
        }
        command
    }
}

fn files(root: &Path) -> BTreeMap<String, Vec<u8>> {
    fn visit(root: &Path, path: &Path, result: &mut BTreeMap<String, Vec<u8>>) {
        if !path.exists() {
            return;
        }
        for entry in fs::read_dir(path).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                visit(root, &path, result);
            } else {
                result.insert(
                    path.strip_prefix(root).unwrap().to_str().unwrap().into(),
                    fs::read(path).unwrap(),
                );
            }
        }
    }
    let mut result = BTreeMap::new();
    visit(root, root, &mut result);
    result
}
fn restore(root: &Path, tree: &BTreeMap<String, Vec<u8>>) {
    fs::create_dir_all(root).unwrap();
    // Preserve the canonical root and all persistent lock inodes across replay.
    for name in files(root).keys() {
        if !tree.contains_key(name) {
            fs::remove_file(root.join(name)).unwrap();
        }
    }
    for (name, raw) in tree {
        let path = root.join(name);
        assert!(
            !Path::new(name).is_absolute()
                && !Path::new(name)
                    .components()
                    .any(|p| p == std::path::Component::ParentDir)
        );
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        if fs::read(&path).ok().as_ref() != Some(raw) {
            fs::write(&path, raw).unwrap();
        }
        if name.ends_with("/tmux") || name.ends_with("/herdr") {
            fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
        }
    }
}

fn replace(raw: &[u8], bindings: &BTreeMap<String, String>) -> Vec<u8> {
    let Ok(text) = std::str::from_utf8(raw) else {
        return raw.to_vec();
    };
    // Longest first keeps a canonical root slot from shadowing its child slots.
    let mut pairs: Vec<_> = bindings.iter().filter(|(a, b)| a != b).collect();
    pairs.sort_by_key(|(a, _)| std::cmp::Reverse(a.len()));
    let mut result = String::new();
    let mut cursor = 0;
    while cursor < text.len() {
        if let Some((a, b)) = pairs
            .iter()
            .find(|(a, _)| text[cursor..].starts_with(a.as_str()))
        {
            result.push_str(b);
            cursor += a.len();
        } else {
            let c = text[cursor..].chars().next().unwrap();
            result.push(c);
            cursor += c.len_utf8();
        }
    }
    result.into_bytes()
}
fn uuid(value: &str) {
    if value.contains('-') {
        assert_eq!(value.len(), 36);
        for at in [8, 13, 18, 23] {
            assert_eq!(value.as_bytes()[at], b'-');
        }
    }
    let hex = value.replace('-', "");
    assert_eq!(hex.len(), 32);
    assert!(
        hex.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    );
    assert_eq!(&hex[12..13], "4");
    assert!(matches!(&hex[16..17], "8" | "9" | "a" | "b"));
}
fn utc(value: &str) {
    let value = value
        .strip_suffix("+00:00")
        .or_else(|| value.strip_suffix('Z'))
        .expect("UTC metadata timezone");
    let (base, fraction) = value
        .split_once('.')
        .map_or((value, None), |(base, fraction)| (base, Some(fraction)));
    if let Some(fraction) = fraction {
        assert!(!fraction.is_empty() && fraction.bytes().all(|b| b.is_ascii_digit()));
    }
    assert_eq!(base.len(), 19);
    for (at, byte) in [(4, b'-'), (7, b'-'), (10, b'T'), (13, b':'), (16, b':')] {
        assert_eq!(base.as_bytes()[at], byte);
    }
    let number = |start, end| {
        let field = &base[start..end];
        assert!(field.bytes().all(|b| b.is_ascii_digit()));
        field.parse::<u32>().unwrap()
    };
    let (year, month, day) = (number(0, 4), number(5, 7), number(8, 10));
    assert!((1..=9999).contains(&year) && (1..=12).contains(&month));
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let days = [
        31,
        if leap { 29 } else { 28 },
        31,
        30,
        31,
        30,
        31,
        31,
        30,
        31,
        30,
        31,
    ];
    assert!((1..=days[month as usize - 1]).contains(&day));
    assert!(number(11, 13) < 24 && number(14, 16) < 60 && number(17, 19) < 60);
}
fn metadata(expected: &Value, actual: &Value, old: &[u8], bindings: &mut BTreeMap<String, String>) {
    match (expected, actual) {
        (Value::Object(a), Value::Object(b)) => {
            for (key, value) in a {
                let bound = String::from_utf8(replace(key.as_bytes(), bindings)).unwrap();
                let Some(observed) = b.get(&bound) else {
                    continue;
                };
                if matches!(
                    key.as_str(),
                    "workspace_id"
                        | "epoch_id"
                        | "action_id"
                        | "claim_id"
                        | "decision_id"
                        | "event_id"
                        | "decided_at"
                        | "ts"
                ) {
                    if let (Some(before), Some(after)) = (value.as_str(), observed.as_str()) {
                        if !old.windows(before.len()).any(|w| w == before.as_bytes()) {
                            if matches!(key.as_str(), "decided_at" | "ts") {
                                utc(before);
                                utc(after);
                            } else {
                                assert_eq!(before.len(), after.len());
                                uuid(before);
                                uuid(after);
                            }
                            if let Some(previous) = bindings.insert(before.into(), after.into()) {
                                assert_eq!(previous, after);
                            }
                        }
                    }
                }
                metadata(value, observed, old, bindings);
            }
        }
        (Value::Array(a), Value::Array(b)) => {
            for (a, b) in a.iter().zip(b) {
                metadata(a, b, old, bindings);
            }
        }
        _ => (),
    }
}
fn discover_json(raw: &[u8]) -> Vec<Value> {
    // Metadata discovery in human output/Markdown is optional, unlike JSONL.
    if let Ok(value) = serde_json::from_slice(raw) {
        return vec![value];
    }
    std::str::from_utf8(raw)
        .unwrap_or("")
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect()
}
fn json_rows(raw: &[u8]) -> Vec<Value> {
    strict_jsonl(raw).expect("strict history/transport JSONL")
}

fn native_warning_profile(source: &Corpus, call: &Call, historical: &Value, expected: &mut Value) {
    const PYTHON_DISABLED: &str = "Checkpoint committed; notice delivery/history failed for clippy: Approved runtime-launch mode is enabled; use action prepare-runtime-launch/inspect/submit. Legacy launch, restart, pane delivery, and agent stop are disabled; use action stop for scoped operator control";
    if historical["warnings"] != serde_json::json!([PYTHON_DISABLED]) {
        return;
    }
    // PIN: Workspace.decision permits native warning presentation for !notice;
    // runtime::notice_targets rejects legacy mode before notifier::deliver's
    // recipient loop. The captured Python receipt and its effects stay intact.
    assert!(matches!(call.args[0].as_str(), "approve" | "suggest"));
    assert_eq!(call.code, 0);
    assert!(call.input.contains_key(CONTROL));
    let control: Value = serde_json::from_slice(&source.blob(&call.input[CONTROL])).unwrap();
    assert_eq!(control["version"], 1);
    assert_eq!(control["action"], "runtime_launch");
    let team: Value = serde_json::from_slice(&source.blob(&call.input["coven.json"])).unwrap();
    assert_eq!(team["agents"], serde_json::json!(["clippy"]));
    assert!(!call.args.iter().any(|arg| arg == "--agent"));
    assert_eq!(historical["outcome"], "committed");
    assert_eq!(historical["sent"], 0);
    assert_eq!(historical["missing"], serde_json::json!([]));
    assert_eq!(
        call.home_input, call.home_output,
        "blocked notices must have no backend effects"
    );
    assert_eq!(
        expected["warnings"],
        serde_json::json!([
            "Checkpoint committed; notice delivery/history failed for clippy: legacy_runtime_disabled"
        ])
    );
    let mut unchanged = historical.clone();
    unchanged["warnings"] = expected["warnings"].clone();
    assert_eq!(
        *expected, unchanged,
        "warning profile may not alter other receipt fields"
    );
    expected["warnings"] = serde_json::json!([
        "Checkpoint committed; notifications unavailable: legacy_runtime_disabled"
    ]);
}

fn json_difference(expected: &Value, actual: &Value, path: &str) -> String {
    match (expected, actual) {
        (Value::Object(expected), Value::Object(actual)) => {
            for key in expected.keys().chain(actual.keys()) {
                let next = format!("{path}/{}", key.replace('~', "~0").replace('/', "~1"));
                match (expected.get(key), actual.get(key)) {
                    (Some(expected), Some(actual)) if expected != actual => {
                        return json_difference(expected, actual, &next);
                    }
                    (None, _) => return format!("{next}: unexpected field"),
                    (_, None) => return format!("{next}: missing field"),
                    _ => (),
                }
            }
        }
        (Value::Array(expected), Value::Array(actual)) => {
            if expected.len() != actual.len() {
                return format!(
                    "{path}: expected {} records, actual {}",
                    expected.len(),
                    actual.len()
                );
            }
            for (index, (expected, actual)) in expected.iter().zip(actual).enumerate() {
                if expected != actual {
                    return json_difference(expected, actual, &format!("{path}/{index}"));
                }
            }
        }
        _ => {
            let brief = |value: &Value| value.to_string().chars().take(320).collect::<String>();
            return format!(
                "{path}: expected {}, actual {} (values limited to 320 characters)",
                brief(expected),
                brief(actual)
            );
        }
    }
    format!("{path}: equal")
}
fn strict_jsonl(raw: &[u8]) -> Result<Vec<Value>, String> {
    // The historical reader accepts a terminal newline, not blank records.
    std::str::from_utf8(raw)
        .map_err(|error| format!("JSONL must be UTF-8: {error}"))?
        .split_terminator('\n')
        .enumerate()
        .map(|(index, line)| {
            serde_json::from_str(line)
                .map_err(|error| format!("invalid JSONL physical record {}: {error}", index + 1))
        })
        .collect()
}

pub fn jsonl_rejection_guards() {
    assert_eq!(json_rows(b"{\"ok\":true}\r\n").len(), 1);
    assert_eq!(json_rows(b"{\"ok\":true}").len(), 1);
    assert!(json_rows(b"").is_empty());
    for suffix in [b"not JSON\n".as_slice(), b"\xff\n", b"\n", b" \t\n"] {
        let mut raw = b"{\"ok\":true}\n".to_vec();
        raw.extend_from_slice(suffix);
        assert!(
            strict_jsonl(&raw).is_err(),
            "malformed appended record accepted"
        );
    }
}

impl Corpus {
    fn load() -> Self {
        let raw = include_bytes!("../retirement/fixtures/integration_lifecycle_runtime.json");
        let provenance: Value = serde_json::from_slice(include_bytes!(
            "../retirement/fixtures/integration_lifecycle_runtime_provenance.json"
        ))
        .unwrap();
        assert_eq!(
            sha(raw),
            "8d3670891a2fc0b6cd82f5747dc2b852317ebcaa95bedda30075b5392915c296"
        );
        assert_eq!(
            sha(include_bytes!(
                "../retirement/fixtures/integration_lifecycle_runtime_provenance.json"
            )),
            "b4a06c1293ed26102853a1003991f72af35fe621f73d09653fbcdc40012cb1ca"
        );
        assert_eq!(sha(raw), provenance["corpus_sha256"]);
        assert_eq!(
            sha(include_bytes!("../../tools/freeze_integration_runtime.py")),
            provenance["capture_tool_sha256"]
        );
        let source: Self = serde_json::from_slice(raw).unwrap();
        assert_eq!(source.schema_version, 1);
        assert_eq!(
            source.historical_commit,
            "a6ab8bfa27a069e21bb6126c1a40f453b5dae252"
        );
        assert!(
            source.historical_failures.is_empty(),
            "historical capture must complete every original guard"
        );
        assert_eq!(
            source
                .scenarios
                .iter()
                .map(|s| s.name.as_str())
                .collect::<Vec<_>>(),
            MANIFEST
        );
        assert_eq!(source.inherited_fd_cli_calls, source.calls.len());
        assert_eq!(source.fd_probe_self_checks, 1);
        assert_eq!(source.calls.len(), 176);
        assert_eq!(
            source
                .scenarios
                .iter()
                .map(|s| s.calls.len())
                .collect::<Vec<_>>(),
            CALL_COUNTS
        );
        assert_eq!(source.routes.values().sum::<usize>(), 176);
        for (digest, encoded) in &source.blobs {
            assert_eq!(*digest, sha(&STANDARD.decode(encoded).unwrap()));
        }
        for (token, recipe) in &source.recipes {
            let raw = source.blob(&recipe.blob);
            let expected = if recipe.kind == "base64" {
                STANDARD.encode(&raw)
            } else if recipe.kind == "framed" {
                let mut bytes = Vec::new();
                for part in [
                    recipe.domain.as_bytes(),
                    recipe.name.as_ref().unwrap().as_bytes(),
                    &raw,
                ] {
                    bytes.extend_from_slice(&(part.len() as u64).to_be_bytes());
                    bytes.extend_from_slice(part);
                }
                format!("{}:{}", recipe.domain, sha(&bytes))
            } else {
                assert!(matches!(recipe.kind.as_str(), "canonical" | "rawsha"));
                format!("{}{}", recipe.domain, sha(&raw))
            };
            assert_eq!(*token, expected, "independent historical digest recipe");
        }
        assert_eq!(
            source
                .scenarios
                .iter()
                .flat_map(|s| s.calls.iter().copied())
                .collect::<Vec<_>>(),
            (0..source.calls.len()).collect::<Vec<_>>()
        );
        for (id, call) in source.calls.iter().enumerate() {
            assert_eq!(id, call.id);
            assert!(
                source
                    .scenarios
                    .iter()
                    .any(|s| s.name == call.scenario && s.calls.contains(&id))
            );
            for key in call
                .input
                .values()
                .chain(call.output.values())
                .chain(call.home_input.values())
                .chain(call.home_output.values())
                .chain([&call.stdout, &call.stderr])
            {
                assert_eq!(*key, sha(&source.blob(key)));
            }
        }
        for route in [
            "action enable-runtime-launch",
            "action prepare-runtime-launch",
            "action submit",
            "action acknowledge-unknown",
            "action stop",
            "approve",
            "suggest",
            "review",
            "send",
            "agent send",
            "down",
            "stop",
        ] {
            assert!(source.routes[route] > 0);
        }
        assert_eq!(
            provenance["source_sha256"]
                .as_object()
                .unwrap()
                .keys()
                .filter(|p| p.starts_with("runner/"))
                .count(),
            25
        );
        source
    }
    fn blob(&self, key: &str) -> Vec<u8> {
        STANDARD.decode(&self.blobs[key]).unwrap()
    }
    fn bind(&self, call: &Call, bindings: &mut BTreeMap<String, String>) {
        let mut evidence = Vec::new();
        for key in call
            .input
            .values()
            .chain(call.output.values())
            .chain(call.home_input.values())
            .chain(call.home_output.values())
            .chain([&call.stdout, &call.stderr])
        {
            evidence.extend(self.blob(key));
            evidence.push(b'\n');
        }
        let mut selected = BTreeSet::new();
        loop {
            let mut added = false;
            let text = String::from_utf8_lossy(&evidence);
            let discovered: Vec<_> = self
                .recipes
                .iter()
                .filter(|(token, _)| !selected.contains(*token) && text.contains(token.as_str()))
                .map(|(k, v)| (k.clone(), self.blob(&v.blob)))
                .collect();
            for (key, raw) in discovered {
                selected.insert(key);
                evidence.extend(raw);
                evidence.push(b'\n');
                added = true;
            }
            if !added {
                break;
            }
        }
        for _ in 0..32 {
            let mut next = bindings.clone();
            for (token, recipe) in &self.recipes {
                if !selected.contains(token) {
                    continue;
                }
                let raw = replace(&self.blob(&recipe.blob), bindings);
                let value = if recipe.kind == "framed" {
                    let name = replace(recipe.name.as_ref().unwrap().as_bytes(), bindings);
                    let mut framed = Vec::new();
                    for part in [recipe.domain.as_bytes(), &name, &raw] {
                        framed.extend_from_slice(&(part.len() as u64).to_be_bytes());
                        framed.extend_from_slice(part);
                    }
                    format!("{}:{}", recipe.domain, sha(&framed))
                } else if recipe.kind == "base64" {
                    STANDARD.encode(&raw)
                } else {
                    format!("{}{}", recipe.domain, sha(&raw))
                };
                next.insert(token.clone(), value);
            }
            if &next == bindings {
                return;
            }
            *bindings = next;
        }
        panic!("historical expected-byte dependency graph did not converge");
    }
    fn tree(&self, tree: &Tree, bindings: &BTreeMap<String, String>) -> BTreeMap<String, Vec<u8>> {
        tree.iter()
            .map(|(name, key)| {
                (
                    String::from_utf8(replace(name.as_bytes(), bindings)).unwrap(),
                    replace(&self.blob(key), bindings),
                )
            })
            .collect()
    }
}

fn records(home: &Path) -> Vec<Value> {
    let raw = match fs::read(home.join(RECORDS)) {
        Ok(raw) => raw,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(error) => panic!("read transport transcript: {error}"),
    };
    json_rows(&raw)
}
fn transport(
    rows: &[Value],
    root: &Path,
    caller: &Path,
    env: &BTreeMap<String, String>,
    frozen: bool,
) {
    for row in rows {
        assert_eq!(
            row["cwd"],
            if frozen { root } else { caller }.to_str().unwrap()
        );
        assert_eq!(row["workspace_lock_present"], true);
        assert_eq!(row["workspace_locked"], false);
        assert_eq!(row["stdin_null"], true);
        assert_eq!(row["inherited_fds"], serde_json::json!([]));
        if frozen {
            let expected: BTreeMap<_, _> = ["PATH", "HOME", "SHELL", "LANG", "LC_ALL", "TERM"]
                .map(|key| (key, env[key].as_str()))
                .into();
            assert_eq!(row["env"], serde_json::to_value(expected).unwrap());
        }
    }
}

pub fn run() {
    jsonl_rejection_guards();
    let source = Corpus::load();
    let mut fixture = Fixture::new();
    #[cfg(target_os = "linux")]
    {
        let mut command = Command::new(std::env::current_exe().unwrap());
        command
            .args([
                "--ignored",
                "--exact",
                "runtime_process_drain_probe",
                "--nocapture",
            ])
            .current_dir(&fixture.suite)
            .env_clear()
            .env("TMPDIR", fixture._temporary.path())
            .env("COVEN_RUNTIME_PIPE_ROLE", "supervisor")
            .env(
                "COVEN_RUNTIME_PIPE_PID",
                fixture.suite.join("pipe-holder.pid"),
            );
        let output = Running::spawn(command, None).finish();
        assert!(
            output.status.success(),
            "pipe-holder regression: {}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
    let old_suite = Path::new(&source.calls[0].root)
        .parent()
        .unwrap()
        .to_str()
        .unwrap();
    let mut counts = BTreeMap::<String, usize>::new();
    let mut skipped = 0;
    for call in &source.calls {
        if matches!(
            call.scenario.as_str(),
            "conditional-submit-race" | "activation-drains-admitted-legacy"
        ) {
            skipped += 1;
            continue;
        }
        let mut bindings = BTreeMap::from([(
            old_suite.to_owned(),
            fixture.suite.to_str().unwrap().to_owned(),
        )]);
        let root =
            PathBuf::from(String::from_utf8(replace(call.root.as_bytes(), &bindings)).unwrap());
        let home =
            PathBuf::from(String::from_utf8(replace(call.home.as_bytes(), &bindings)).unwrap());
        fs::create_dir_all(&root).unwrap();
        fs::create_dir_all(&home).unwrap();
        let stat = fs::metadata(&root).unwrap();
        for (key, value) in [("device", stat.dev()), ("inode", stat.ino())] {
            for separator in [":", ": "] {
                let before = format!("\"{key}\"{separator}{}", call.location[key]);
                let after = format!("\"{key}\"{separator}{value}");
                bindings.insert(before.replace('"', "\\\""), after.replace('"', "\\\""));
                bindings.insert(before, after);
            }
        }
        source.bind(call, &mut bindings);
        let mut input = source.tree(&call.input, &bindings);
        // Historical ELF blobs remain hash-checked evidence only. Every viable
        // PATH image is the fixture compiled on this machine, never captured code.
        for directory in ["selected", "unused"] {
            for backend in ["tmux", "herdr"] {
                if let Some(raw) = input.get_mut(&format!("{directory}/{backend}")) {
                    *raw = fixture.backend.clone();
                }
            }
        }
        let home_input = source.tree(&call.home_input, &bindings);
        restore(&root, &input);
        restore(&home, &home_input);
        for directory in ["selected", "unused", "bad-interpreter"] {
            for backend in ["tmux", "herdr"] {
                let path = root.join(directory).join(backend);
                if path.exists() {
                    let bytes = fs::read(&path).unwrap();
                    if directory == "bad-interpreter" {
                        assert!(bytes.starts_with(b"#!"));
                        assert_ne!(bytes, fixture.backend);
                    } else {
                        assert_eq!(
                            bytes, fixture.backend,
                            "viable workspace candidate must be locally compiled"
                        );
                    }
                    assert_eq!(
                        fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                        0o755
                    );
                }
            }
        }
        let lock_inodes: Vec<_> = ["state/.workspace.lock", "state/.runtime-transport.lock"]
            .into_iter()
            .filter_map(|name| fs::metadata(root.join(name)).ok().map(|m| (name, m.ino())))
            .collect();
        let caller =
            PathBuf::from(String::from_utf8(replace(call.caller.as_bytes(), &bindings)).unwrap());
        fs::create_dir_all(&caller).unwrap();
        // Caller-relative PATH has viable candidates at both roots. The captured
        // workspace tree contains the reviewed candidates; mirror them at caller.
        if caller != root {
            for directory in ["bad-interpreter", "selected", "unused"] {
                fs::create_dir_all(caller.join(directory)).unwrap();
                for backend in ["tmux", "herdr"] {
                    let path = root.join(directory).join(backend);
                    if path.exists() {
                        let bytes = fs::read(&path).unwrap();
                        let bytes = if directory == "bad-interpreter" {
                            replace(
                                &bytes,
                                &BTreeMap::from([(
                                    root.to_str().unwrap().into(),
                                    caller.to_str().unwrap().into(),
                                )]),
                            )
                        } else {
                            fixture.backend.clone()
                        };
                        fs::write(caller.join(directory).join(backend), bytes).unwrap();
                        fs::set_permissions(
                            caller.join(directory).join(backend),
                            fs::Permissions::from_mode(0o755),
                        )
                        .unwrap();
                        let bytes = fs::read(caller.join(directory).join(backend)).unwrap();
                        if directory == "bad-interpreter" {
                            assert!(bytes.starts_with(b"#!"));
                            assert_ne!(bytes, fixture.backend);
                        } else {
                            assert_eq!(
                                bytes, fixture.backend,
                                "viable caller candidate must be locally compiled"
                            );
                        }
                        assert_eq!(
                            fs::metadata(caller.join(directory).join(backend))
                                .unwrap()
                                .permissions()
                                .mode()
                                & 0o777,
                            0o755
                        );
                    }
                }
            }
        }
        let env: BTreeMap<_, _> = call
            .env
            .iter()
            .map(|(key, value)| {
                (
                    key.clone(),
                    String::from_utf8(replace(value.as_bytes(), &bindings)).unwrap(),
                )
            })
            .collect();
        let args: Vec<_> = call
            .args
            .iter()
            .map(|arg| String::from_utf8(replace(arg.as_bytes(), &bindings)).unwrap())
            .collect();
        let stdin = call.stdin.as_ref().map(|key| source.blob(key));
        let command = fixture.command(&caller, &env, &args);
        let result = Running::spawn(command, stdin.as_deref()).finish();
        assert_eq!(
            result.status.code(),
            Some(call.code),
            "call {} {:?}: {}",
            call.id,
            args,
            String::from_utf8_lossy(&result.stderr)
        );
        if call.code == 0 {
            assert!(result.stderr.is_empty(), "call {}", call.id);
        }
        let output = files(&root);
        if args
            .get(..2)
            .is_some_and(|a| a == ["action", "inspect"] || a == ["checkpoint", "inspect"])
        {
            assert_eq!(
                output, input,
                "read-only inspection wrote state at call {}",
                call.id
            );
            assert_eq!(files(&home), home_input);
        }
        let old = input.values().flatten().copied().collect::<Vec<_>>();
        for (name, key) in &call.output {
            let expected = source.blob(key);
            let bound_name = String::from_utf8(replace(name.as_bytes(), &bindings)).unwrap();
            if let Some(actual) = output.get(&bound_name) {
                let history = matches!(name.as_str(), "logs/events.jsonl" | "logs/messages.jsonl");
                let expected = if history {
                    json_rows(&expected)
                } else {
                    discover_json(&expected)
                };
                let actual = if history {
                    json_rows(actual)
                } else {
                    discover_json(actual)
                };
                for (a, b) in expected.iter().zip(actual) {
                    metadata(a, &b, &old, &mut bindings);
                }
            }
        }
        for (a, b) in discover_json(&source.blob(&call.stdout))
            .iter()
            .zip(discover_json(&result.stdout))
        {
            metadata(a, &b, &old, &mut bindings);
        }
        source.bind(call, &mut bindings);
        let expected = replace(
            &source.blob(call.native_stdout.as_ref().unwrap_or(&call.stdout)),
            &bindings,
        );
        if call.scenario.starts_with("fresh-") && args.get(1).is_some_and(|s| s == "submit") {
            assert!(String::from_utf8_lossy(&result.stdout).contains("literal snow \u{96ea}"));
            assert_eq!(
                result.stdout.windows(4).any(|w| w == b"\n  \""),
                !args.iter().any(|s| s == "--json")
            );
        }
        if args[0] == "review" {
            let text = String::from_utf8_lossy(&result.stdout);
            let expected = String::from_utf8_lossy(&expected);
            let snapshot = expected
                .lines()
                .find(|s| s.starts_with("Snapshot: "))
                .unwrap();
            assert!(text.contains(snapshot));
        } else if args[0] != "init" && call.code == 0
            || args.first().is_some_and(|s| s == "action") && !result.stdout.is_empty()
        {
            if let Ok(mut expected) = serde_json::from_slice::<Value>(&expected) {
                assert!(result.stdout.ends_with(b"\n") && !result.stdout.ends_with(b"\n\n"));
                let historical: Value =
                    serde_json::from_slice(&replace(&source.blob(&call.stdout), &bindings))
                        .unwrap();
                native_warning_profile(&source, call, &historical, &mut expected);
                let actual: Value =
                    serde_json::from_slice(&result.stdout).unwrap_or_else(|error| {
                        panic!(
                            "scenario {} call {} {:?}: invalid native JSON: {error}",
                            call.scenario, call.id, args
                        )
                    });
                assert!(
                    actual == expected,
                    "scenario {} call {} {:?}; historical stdout SHA256 {}; projected stdout SHA256 {}; first difference {}",
                    call.scenario,
                    call.id,
                    args,
                    call.stdout,
                    call.native_stdout.as_ref().unwrap_or(&call.stdout),
                    json_difference(&expected, &actual, "$")
                );
            } else {
                assert_eq!(result.stdout, expected, "call {} {:?}", call.id, args);
            }
        }
        let expected_tree = source.tree(&call.output, &bindings);
        for name in output
            .keys()
            .chain(expected_tree.keys())
            .collect::<BTreeSet<_>>()
        {
            if name == CONTROL
                || name.starts_with("state/actions/")
                || name.starts_with("checkpoints/")
            {
                let actual = output.get(name);
                let expected = expected_tree.get(name);
                if actual != expected {
                    let first = actual.zip(expected).map(|(actual, expected)| {
                        actual
                            .iter()
                            .zip(expected)
                            .position(|(a, b)| a != b)
                            .unwrap_or(actual.len().min(expected.len()))
                    });
                    panic!(
                        "scenario {} call {} raw authority/checkpoint {name}: expected bytes/SHA256 {:?}, actual bytes/SHA256 {:?}, first differing offset {first:?}",
                        call.scenario,
                        call.id,
                        expected.map(|raw| (raw.len(), sha(raw))),
                        actual.map(|raw| (raw.len(), sha(raw)))
                    );
                }
            }
            if name == "logs/events.jsonl" || name == "logs/messages.jsonl" {
                assert_eq!(
                    json_rows(output.get(name).map(Vec::as_slice).unwrap_or_default()),
                    json_rows(
                        expected_tree
                            .get(name)
                            .map(Vec::as_slice)
                            .unwrap_or_default()
                    ),
                    "history {name} call {}",
                    call.id
                );
            }
        }
        let rows = records(&home);
        let start = json_rows(
            home_input
                .get(RECORDS)
                .map(Vec::as_slice)
                .unwrap_or_default(),
        )
        .len();
        transport(
            &rows[start..],
            &root,
            &caller,
            &env,
            call.input.contains_key(CONTROL),
        );
        let expected_rows = json_rows(
            &source
                .tree(&call.home_output, &bindings)
                .get(RECORDS)
                .cloned()
                .unwrap_or_default(),
        );
        assert_eq!(
            rows.len(),
            expected_rows.len(),
            "backend call count {}",
            call.id
        );
        for (actual, expected) in rows.iter().zip(&expected_rows).skip(start) {
            for key in [
                "backend",
                "image",
                "argv",
                "cwd",
                "env",
                "inherited_fds",
                "workspace_lock_present",
                "workspace_locked",
            ] {
                assert_eq!(actual[key], expected[key], "backend {key} call {}", call.id);
            }
        }
        if call.scenario.starts_with("fresh-")
            && args.get(1).is_some_and(|s| s == "submit")
            && start == 0
        {
            let backend = env["COVEN_MULTIPLEXER"].as_str();
            let launched = rows
                .iter()
                .find(|r| {
                    if backend == "tmux" {
                        r["argv"][0] == "new-window"
                    } else {
                        r["argv"][0] == "pane"
                            && r["argv"][1] == "run"
                            && r["argv"][2] == "fixture_agent"
                    }
                })
                .unwrap();
            let sent = rows
                .iter()
                .find(|r| {
                    if backend == "tmux" {
                        r["argv"][0] == "send-keys"
                    } else {
                        r["argv"][0] == "pane" && r["argv"][1] == "send-text"
                    }
                })
                .unwrap();
            assert!(
                sent["at_ns"].as_u64().unwrap() - launched["at_ns"].as_u64().unwrap()
                    >= 4_900_000_000
            );
        }
        if call.code != 0 && result.stdout.is_empty() {
            assert!(!result.stderr.is_empty());
            assert_eq!(files(&root), input, "rejected CLI wrote workspace");
            assert_eq!(files(&home), home_input);
            if call.scenario == "raw-tampered-inputs" {
                assert!(
                    String::from_utf8_lossy(&result.stderr)
                        .contains("action_captured_inputs_changed")
                );
            }
        }
        *counts.entry(call.scenario.clone()).or_default() += 1;
        assert_eq!(fs::metadata(&root).unwrap().ino(), stat.ino());
        for (name, inode) in lock_inodes {
            assert_eq!(
                fs::metadata(root.join(name)).unwrap().ino(),
                inode,
                "persistent {name} inode"
            );
        }
    }
    live_contention(&source, &mut fixture, old_suite, &mut counts);
    assert_eq!(counts.values().sum::<usize>(), source.calls.len());
    assert_eq!(fixture.calls, source.calls.len());
    assert_eq!(fixture.routes, source.routes);
    assert_eq!(
        counts.keys().map(String::as_str).collect::<BTreeSet<_>>(),
        MANIFEST.into_iter().collect()
    );
    println!(
        "{}",
        serde_json::json!({"scenario_count":16,"calls_by_scenario":counts,"historical_calls":source.calls.len(),"native_cli_calls":fixture.calls,"live_contention_historical_calls":skipped,"fd_probe_self_checks":1})
    );
    fixture
        ._temporary
        .close()
        .expect("remove exact owned runtime fixture after children reaped");
}

fn live_contention(
    source: &Corpus,
    fixture: &mut Fixture,
    old_suite: &str,
    counts: &mut BTreeMap<String, usize>,
) {
    for name in [
        "conditional-submit-race",
        "activation-drains-admitted-legacy",
    ] {
        let calls_before = fixture.calls;
        let scenario = source.scenarios.iter().find(|s| s.name == name).unwrap();
        let first = &source.calls[scenario.calls[0]];
        let bindings = BTreeMap::from([(
            old_suite.to_owned(),
            fixture.suite.to_str().unwrap().to_owned(),
        )]);
        let root =
            PathBuf::from(String::from_utf8(replace(first.root.as_bytes(), &bindings)).unwrap());
        let home =
            PathBuf::from(String::from_utf8(replace(first.home.as_bytes(), &bindings)).unwrap());
        fs::create_dir_all(&root).unwrap();
        fs::create_dir_all(&home).unwrap();
        let env: BTreeMap<_, _> = first
            .env
            .iter()
            .map(|(k, v)| {
                (
                    k.clone(),
                    String::from_utf8(replace(v.as_bytes(), &bindings)).unwrap(),
                )
            })
            .collect();
        let invoke = |fixture: &mut Fixture, args: Vec<String>, code: i32| {
            let out = Running::spawn(fixture.command(&root, &env, &args), None).finish();
            assert_eq!(
                out.status.code(),
                Some(code),
                "{:?} {}",
                args,
                String::from_utf8_lossy(&out.stderr)
            );
            out
        };
        let init = first
            .args
            .iter()
            .map(|s| String::from_utf8(replace(s.as_bytes(), &bindings)).unwrap())
            .collect();
        invoke(fixture, init, 0);
        fs::write(
            root.join("prompts/clippy.start.txt"),
            "literal snow \u{96ea}; quotes ' and \"; not a shell $(touch forbidden)\nsecond line",
        )
        .unwrap();
        let action = |fixture: &mut Fixture, args: Vec<String>, code: i32| {
            let mut command = vec!["action".into()];
            command.extend(args);
            command.push("--json".into());
            serde_json::from_slice::<Value>(&invoke(fixture, command, code).stdout).unwrap()
        };
        let control = |barrier: &str| {
            for file in ["runtime-fixture-entered", "runtime-fixture-release"] {
                let _ = fs::remove_file(home.join(file));
            }
            fs::write(
                home.join("runtime-fixture-control"),
                format!("workspace={}\nbarrier={barrier}\n", root.display()),
            )
            .unwrap();
        };
        if name == "conditional-submit-race" {
            control("");
            action(fixture, vec!["enable-runtime-launch".into()], 0);
            action(fixture, vec!["enable-runtime-launch".into()], 0);
            let prepared = action(fixture, vec!["prepare-runtime-launch".into()], 0);
            action(
                fixture,
                vec![
                    "inspect".into(),
                    prepared["action_id"].as_str().unwrap().into(),
                ],
                0,
            );
            let checkpoint = prepared["checkpoint"].as_str().unwrap();
            let decision: Value = serde_json::from_slice(
                &invoke(
                    fixture,
                    vec![
                        "approve".into(),
                        checkpoint.into(),
                        "--message".into(),
                        "Reviewed literal \u{96ea}".into(),
                        "--expect-revision".into(),
                        prepared["checkpoint_revision"].as_str().unwrap().into(),
                        "--json".into(),
                    ],
                    0,
                )
                .stdout,
            )
            .unwrap();
            let view: Value = serde_json::from_slice(
                &invoke(
                    fixture,
                    vec![
                        "checkpoint".into(),
                        "inspect".into(),
                        checkpoint.into(),
                        "--json".into(),
                    ],
                    0,
                )
                .stdout,
            )
            .unwrap();
            assert_eq!(view["revision"], decision["after_revision"]);
            let submit = vec![
                "submit".into(),
                prepared["action_id"].as_str().unwrap().into(),
                "--expect-manifest".into(),
                prepared["manifest_digest"].as_str().unwrap().into(),
                "--expect-checkpoint".into(),
                decision["after_revision"].as_str().unwrap().into(),
                "--expect-decision".into(),
                decision["decision_id"].as_str().unwrap().into(),
            ];
            control("new-session");
            let mut args = vec!["action".into()];
            args.extend(submit.clone());
            args.push("--json".into());
            let mut child = Running::spawn(fixture.command(&root, &env, &args), None);
            wait_entered(&home);
            let durable: Value =
                serde_json::from_slice(&fs::read(root.join(CONTROL)).unwrap()).unwrap();
            let claim = &durable["claims"][prepared["action_id"].as_str().unwrap()];
            assert_eq!(claim["status"], "claimed");
            assert!(claim["report"].is_null());
            let replay = action(fixture, submit.clone(), 2);
            assert_eq!(replay["outcome"], "claimed");
            assert_eq!(replay["replayed"], true);
            assert_eq!(replay["claim"], *claim);
            let mut conflict = submit.clone();
            *conflict.last_mut().unwrap() = "a".repeat(32);
            let before = files(&root);
            let mut args = vec!["action".into()];
            args.extend(conflict);
            args.push("--json".into());
            invoke(fixture, args, 1);
            assert_eq!(files(&root), before);
            invoke(
                fixture,
                vec!["goal".into(), "changed while transport is in flight".into()],
                0,
            );
            assert!(child.pending());
            fs::write(home.join("runtime-fixture-release"), b"").unwrap();
            let out = child.finish();
            assert!(
                out.status.success(),
                "{}",
                String::from_utf8_lossy(&out.stderr)
            );
            let result: Value = serde_json::from_slice(&out.stdout).unwrap();
            assert_eq!(result["claim"]["claim_id"], claim["claim_id"]);
            assert_eq!(
                result["claim"]["plan"]["agents"][0]["starter"],
                "literal snow \u{96ea}; quotes ' and \"; not a shell $(touch forbidden)\nsecond line"
            );
            let rows = records(&home);
            assert_eq!(
                rows.iter()
                    .filter(|r| r["argv"][0] == "new-session")
                    .count(),
                1
            );
            assert!(
                rows.iter()
                    .any(|r| r["argv"].as_array().unwrap().iter().any(|a| a
                        .as_str()
                        .is_some_and(|s| s.contains("literal snow \u{96ea}"))))
            );
            transport(&rows, &root, &root, &env, true);
        } else {
            fs::write(home.join("runtime-fixture-tmux-state"), "legacy").unwrap();
            control("send-keys");
            let mut delivery = Running::spawn(
                fixture.command(
                    &root,
                    &env,
                    &[
                        "send".into(),
                        "clippy".into(),
                        "admitted-before-activation".into(),
                    ],
                ),
                None,
            );
            wait_entered(&home);
            let mut activation = Running::spawn(
                fixture.command(
                    &root,
                    &env,
                    &[
                        "action".into(),
                        "enable-runtime-launch".into(),
                        "--json".into(),
                    ],
                ),
                None,
            );
            std::thread::sleep(Duration::from_millis(250));
            assert!(activation.pending());
            assert!(!root.join(CONTROL).exists());
            invoke(
                fixture,
                vec![
                    "goal".into(),
                    "writer not blocked by waiting activation".into(),
                ],
                0,
            );
            assert!(delivery.pending());
            fs::write(home.join("runtime-fixture-release"), b"").unwrap();
            assert!(delivery.finish().status.success());
            let out = activation.finish();
            assert!(out.status.success());
            assert_eq!(
                serde_json::from_slice::<Value>(&out.stdout).unwrap()["outcome"],
                "enabled"
            );
            let before = records(&home);
            invoke(
                fixture,
                vec!["send".into(), "clippy".into(), "after-activation".into()],
                1,
            );
            assert_eq!(records(&home), before);
            transport(&before, &root, &root, &env, false);
        }
        assert_eq!(
            fixture.calls - calls_before,
            scenario.calls.len(),
            "original nested CLI accounting for {name}"
        );
        counts.insert(name.into(), fixture.calls - calls_before);
    }
}
fn wait_entered(home: &Path) {
    let deadline = Instant::now() + Duration::from_secs(8);
    while !home.join("runtime-fixture-entered").exists() {
        assert!(
            Instant::now() < deadline,
            "backend never reached I/O barrier"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}
