//! Native CLI driver for all original 53 lifecycle cases. Pane scripts are data.
#[path = "integration_lifecycle_legacy_expectations.rs"]
mod expected;
use expected::{Bindings, Files, blob, files, frozen, rows, snapshot};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io::{Read, Write},
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::fs::{MetadataExt, PermissionsExt, symlink},
    },
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

const UNICODE: &str =
    "literal snow \u{96ea}; quotes ' and \"; not a shell $(touch forbidden)\nsecond line";
const CONTROL: &str = "state/runtime-launch-control.json";

fn panic_text(error: Box<dyn std::any::Any + Send>) -> String {
    if let Some(text) = error.downcast_ref::<String>() {
        text.clone()
    } else if let Some(text) = error.downcast_ref::<&str>() {
        text.to_string()
    } else {
        "non-string assertion failure".into()
    }
}

struct Descriptors {
    low: File,
    high: File,
}
impl Descriptors {
    fn new() -> Self {
        let low = File::open("/dev/null").unwrap();
        assert_eq!(unsafe { libc::fcntl(low.as_raw_fd(), libc::F_SETFD, 0) }, 0);
        let high = unsafe { libc::fcntl(low.as_raw_fd(), libc::F_DUPFD, 2048) };
        assert!((3..1024).contains(&low.as_raw_fd()) && (2048..4096).contains(&high));
        Self {
            low,
            high: unsafe { File::from_raw_fd(high) },
        }
    }
    fn numbers(&self) -> Vec<i32> {
        vec![self.low.as_raw_fd(), self.high.as_raw_fd()]
    }
}

struct Process {
    child: Child,
    stdout: Arc<Mutex<Vec<u8>>>,
    stderr: Arc<Mutex<Vec<u8>>>,
    readers: Vec<JoinHandle<()>>,
    completed: mpsc::Receiver<std::io::Result<bool>>,
    pending: usize,
    eofs: usize,
    cancel: Arc<AtomicBool>,
    owns_group: bool,
    cleanup_deadline: Option<Instant>,
}
impl Process {
    fn spawn(command: &mut Command) -> Self {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
        let mut child = command.spawn().unwrap();
        let stdout = Arc::new(Mutex::new(vec![]));
        let stderr = Arc::new(Mutex::new(vec![]));
        let cancel = Arc::new(AtomicBool::new(false));
        let (complete, completed) = mpsc::channel();
        fn pump(
            mut input: impl Read + AsRawFd + Send + 'static,
            buffer: Arc<Mutex<Vec<u8>>>,
            cancel: Arc<AtomicBool>,
            complete: mpsc::Sender<std::io::Result<bool>>,
        ) -> JoinHandle<()> {
            thread::spawn(move || {
                let result = (|| {
                    let flags = unsafe { libc::fcntl(input.as_raw_fd(), libc::F_GETFL) };
                    if flags < 0
                        || unsafe {
                            libc::fcntl(input.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK)
                        } < 0
                    {
                        return Err(std::io::Error::last_os_error());
                    }
                    let mut chunk = [0; 8192];
                    loop {
                        if cancel.load(Ordering::Acquire) {
                            return Ok(false);
                        }
                        match input.read(&mut chunk) {
                            Ok(0) => return Ok(true),
                            Ok(n) => buffer.lock().unwrap().extend_from_slice(&chunk[..n]),
                            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
                            Err(e) => return Err(e),
                        }
                        if cancel.load(Ordering::Acquire) {
                            return Ok(false);
                        }
                        thread::sleep(Duration::from_millis(2));
                    }
                })();
                // Close the pipe before announcing completion, not after send.
                drop(input);
                let _ = complete.send(result);
            })
        }
        let mut readers = vec![];
        if let Some(pipe) = child.stdout.take() {
            readers.push(pump(pipe, stdout.clone(), cancel.clone(), complete.clone()));
        }
        if let Some(pipe) = child.stderr.take() {
            readers.push(pump(pipe, stderr.clone(), cancel.clone(), complete.clone()));
        }
        Self {
            child,
            stdout,
            stderr,
            pending: readers.len(),
            eofs: 0,
            readers,
            completed,
            cancel,
            owns_group: true,
            cleanup_deadline: None,
        }
    }
    fn write(&mut self, input: &[u8]) {
        self.child.stdin.as_mut().unwrap().write_all(input).unwrap();
        self.child.stdin.as_mut().unwrap().flush().unwrap();
    }
    fn running(&mut self) -> bool {
        self.child.try_wait().unwrap().is_none()
    }
    fn finish(&mut self) -> (i32, Vec<u8>, Vec<u8>) {
        self.finish_for(Duration::from_secs(25))
            .unwrap_or_else(|error| panic!("{error}"))
    }
    fn finish_for(&mut self, timeout: Duration) -> Result<(i32, Vec<u8>, Vec<u8>), String> {
        self.child.stdin.take();
        let deadline = Instant::now() + timeout;
        let result: Result<(i32, Vec<u8>, Vec<u8>), String> = (|| {
            let status = loop {
                if let Some(status) = self.child.try_wait().map_err(|e| e.to_string())? {
                    break status;
                }
                if Instant::now() >= deadline {
                    return Err("native CLI leader deadline".into());
                }
                thread::sleep(Duration::from_millis(10));
            };
            while self.pending != 0 {
                let remaining = deadline.saturating_duration_since(Instant::now());
                let eof = self
                    .completed
                    .recv_timeout(remaining)
                    .map_err(|e| format!("native CLI pipe deadline/completion: {e}"))?
                    .map_err(|e| e.to_string())?;
                self.pending -= 1;
                if !eof {
                    return Err("native CLI reader cancelled before EOF".into());
                }
                self.eofs += 1;
            }
            while !self.readers.iter().all(JoinHandle::is_finished) {
                if Instant::now() >= deadline {
                    return Err("native CLI reader return deadline".into());
                }
                thread::sleep(Duration::from_millis(2));
            }
            for reader in self.readers.drain(..) {
                reader
                    .join()
                    .map_err(|_| "native CLI reader panicked".to_string())?;
            }
            Ok((
                status.code().unwrap_or(-1),
                self.stdout.lock().unwrap().clone(),
                self.stderr.lock().unwrap().clone(),
            ))
        })();
        match result {
            Ok(output) => Ok(output),
            Err(error) => match self.cleanup() {
                Ok(()) => Err(error),
                Err(cleanup) => Err(format!("{error}; {cleanup}")),
            },
        }
    }
    fn cleanup(&mut self) -> Result<(), String> {
        if !self.owns_group {
            return Ok(());
        }
        // Group ownership survives try_wait/reap of the leader. A descendant
        // may still own either pipe even after the direct child has exited.
        // Drop retries share this deadline; error unwinding cannot reset the
        // cleanup budget and start another unbounded wait.
        let deadline = *self
            .cleanup_deadline
            .get_or_insert_with(|| Instant::now() + Duration::from_secs(2));
        let killed = unsafe { libc::kill(-(self.child.id() as i32), libc::SIGKILL) };
        let kill_error = if killed < 0 {
            let error = std::io::Error::last_os_error();
            (error.raw_os_error() != Some(libc::ESRCH)).then(|| error.to_string())
        } else {
            None
        };
        self.child.stdin.take();
        loop {
            let reaped = self.child.try_wait().map_err(|e| e.to_string())?.is_some();
            if reaped && self.readers.iter().all(JoinHandle::is_finished) {
                break;
            }
            if Instant::now() >= deadline {
                return Err("owned legacy group cleanup deadline (leader reap/readers)".into());
            }
            // Allow killed-group pipes to drain to EOF first; cancellation of
            // nonblocking readers bounds cleanup even if an escaped process
            // still owns a writer. Both phases share the same two-second cap.
            if deadline.saturating_duration_since(Instant::now()) <= Duration::from_secs(1) {
                self.cancel.store(true, Ordering::Release);
            }
            thread::sleep(Duration::from_millis(2));
        }
        for reader in self.readers.drain(..) {
            reader
                .join()
                .map_err(|_| "legacy cleanup reader panicked".to_string())?;
        }
        for completion in self.completed.try_iter() {
            self.pending = self.pending.saturating_sub(1);
            if completion.map_err(|e| e.to_string())? {
                self.eofs += 1;
            }
        }
        self.owns_group = false;
        if let Some(error) = kill_error {
            return Err(format!("legacy group termination failed: {error}"));
        }
        Ok(())
    }
}
impl Drop for Process {
    fn drop(&mut self) {
        if let Err(error) = self.cleanup() {
            eprintln!("{error}");
            if !thread::panicking() {
                panic!("{error}");
            }
        }
    }
}

const PIPE_PROBE: &str = "legacy_lifecycle_pipe_holder_probe";
const PIPE_MODE: &str = "COVEN_LEGACY_PIPE_PROBE_MODE";
const PIPE_MARKER: &str = "COVEN_LEGACY_PIPE_PROBE_MARKER";

/// Only the explicitly selected ignored self-exec test enters these inert modes.
pub fn pipe_holder_probe() {
    let marker = PathBuf::from(std::env::var_os(PIPE_MARKER).expect("explicit owned probe marker"));
    match std::env::var(PIPE_MODE).as_deref() {
        Ok("holder") => {
            println!("inert descendant retains stdout");
            eprintln!("inert descendant retains stderr");
            let pending = marker.with_extension("pending");
            fs::write(
                &pending,
                format!("{} {}", std::process::id(), unsafe { libc::getpgrp() }),
            )
            .unwrap();
            fs::rename(pending, marker).unwrap();
            loop {
                thread::sleep(Duration::from_secs(1));
            }
        }
        Ok("leader") => {
            // Intentionally orphan a pipe holder; the parent owns group cleanup.
            // The forked child uses only async-signal-safe calls until killed.
            let pid = unsafe { libc::fork() };
            assert!(pid >= 0, "{}", std::io::Error::last_os_error());
            if pid == 0 {
                unsafe {
                    let stdout = b"inert descendant retains stdout\n";
                    libc::write(libc::STDOUT_FILENO, stdout.as_ptr().cast(), stdout.len());
                    let stderr = b"inert descendant retains stderr\n";
                    libc::write(libc::STDERR_FILENO, stderr.as_ptr().cast(), stderr.len());
                    loop {
                        libc::pause();
                    }
                }
            }
            let pending = marker.with_extension("pending");
            fs::write(&pending, format!("{pid} {}", unsafe { libc::getpgrp() })).unwrap();
            fs::rename(pending, &marker).unwrap();
            let deadline = Instant::now() + Duration::from_secs(5);
            while !marker.exists() {
                assert!(Instant::now() < deadline, "inert holder did not start");
                thread::sleep(Duration::from_millis(2));
            }
            // Returning exits this test executable without waiting for the
            // descendant, which intentionally keeps both capture pipes open.
        }
        mode => panic!("explicit inert pipe probe mode required: {mode:?}"),
    }
}

fn descendant_pipe_deadline(root: &Path) {
    let marker = root.join("inert-pipe-holder.pid");
    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .args([
            "--ignored",
            "--exact",
            PIPE_PROBE,
            "--nocapture",
            "--test-threads=1",
        ])
        .env_clear()
        .env(PIPE_MODE, "leader")
        .env(PIPE_MARKER, &marker)
        .env("TMPDIR", root)
        .current_dir(root)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut process = Process::spawn(&mut command);
    let deadline = Instant::now() + Duration::from_secs(5);
    while process.running() {
        assert!(Instant::now() < deadline, "inert leader did not exit");
        thread::sleep(Duration::from_millis(2));
    }
    let identity = fs::read_to_string(&marker).unwrap();
    let identity: Vec<u32> = identity
        .split_whitespace()
        .map(|part| part.parse().unwrap())
        .collect();
    assert_eq!(identity.len(), 2);
    assert_ne!(
        identity[0],
        process.child.id(),
        "holder must be a descendant"
    );
    assert_eq!(
        identity[1],
        process.child.id(),
        "holder must remain in the owned group"
    );
    assert!(
        process.owns_group,
        "leader reap must retain group ownership"
    );
    assert_eq!(process.pending, 2);
    assert!(
        process.readers.iter().all(|reader| !reader.is_finished()),
        "both pipes must still be held open"
    );
    let timeout = Duration::from_millis(150);
    let start = Instant::now();
    let error = process.finish_for(timeout).unwrap_err();
    assert!(error.contains("pipe deadline/completion"), "{error}");
    assert!(!error.contains("; "), "cleanup must succeed: {error}");
    assert!(start.elapsed() >= timeout);
    assert!(
        start.elapsed() < timeout + Duration::from_secs(3),
        "pipe timeout/cleanup exceeded its budget"
    );
    assert!(!process.owns_group && process.readers.is_empty());
    assert_eq!(
        process.eofs, 2,
        "group termination must release both descendant-held pipes, not merely cancel readers"
    );
    assert!(
        process.child.try_wait().unwrap().is_some(),
        "leader must be reaped before fixture cleanup"
    );
    fs::remove_file(marker).unwrap();
}

struct Suite {
    root: PathBuf,
    bin: PathBuf,
    corpus: Value,
    current: String,
    attempted: Vec<String>,
    completed: Vec<String>,
    failures: Vec<(String, String)>,
    used: BTreeSet<usize>,
    routes: BTreeMap<String, usize>,
    calls: usize,
    descriptor_calls: usize,
    backend_calls: usize,
    required_failures: usize,
}
impl Suite {
    fn new(root: &Path, fixture: &Path) -> Self {
        let bin = root.join("native only 'quoted bin");
        fs::create_dir(&bin).unwrap();
        for name in ["tmux", "herdr"] {
            fs::copy(fixture, bin.join(name)).unwrap();
            fs::set_permissions(bin.join(name), fs::Permissions::from_mode(0o755)).unwrap();
        }
        symlink(env!("CARGO_BIN_EXE_coven"), bin.join("coven")).unwrap();
        assert_eq!(fs::read_dir(&bin).unwrap().count(), 3);
        Self {
            root: root.into(),
            bin,
            corpus: expected::corpus(),
            current: String::new(),
            attempted: vec![],
            completed: vec![],
            failures: vec![],
            used: BTreeSet::new(),
            routes: BTreeMap::new(),
            calls: 0,
            descriptor_calls: 0,
            backend_calls: 0,
            required_failures: 0,
        }
    }
    fn case(&mut self, name: &str, function: impl FnOnce(&mut Self)) {
        let ordinal = self.attempted.len();
        assert_eq!(
            self.corpus["cases"][ordinal], name,
            "original ordered scenario manifest"
        );
        self.current = name.into();
        self.attempted.push(name.into());
        let before = self.failures.len();
        match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| function(self))) {
            Ok(()) if self.failures.len() == before => self.completed.push(name.into()),
            Ok(()) => {}
            Err(error) => self.failures.push((name.into(), panic_text(error))),
        }
    }
    fn workspace(&self, name: &str, backend: &str) -> Workspace {
        let root = self.root.join(name);
        let home = self.root.join(format!("{name}-home"));
        let caller = self.root.join(format!("{name}-caller"));
        for path in [&root, &home, &caller] {
            fs::create_dir(path).unwrap();
        }
        let env = BTreeMap::from([
            ("PATH".into(), self.bin.to_str().unwrap().into()),
            ("HOME".into(), home.to_str().unwrap().into()),
            ("SHELL".into(), "/bin/sh".into()),
            ("LANG".into(), "C.UTF-8".into()),
            ("LC_ALL".into(), "C.UTF-8".into()),
            ("TERM".into(), "xterm-256color".into()),
            (
                "COVEN_COMMAND".into(),
                self.bin.join("coven").to_str().unwrap().into(),
            ),
            ("COVEN_MULTIPLEXER".into(), backend.into()),
            (
                "COVEN_LEGACY_SENTINEL".into(),
                "all caller environment must survive".into(),
            ),
        ]);
        let w = Workspace {
            root,
            home,
            caller,
            backend: backend.into(),
            env,
            bindings: Bindings::new(self.corpus["captured_root"].as_str().unwrap(), &self.root),
            inode: 0,
        };
        w.control(&[]);
        w
    }
    fn initialized(&mut self, name: &str, backend: &str) -> Workspace {
        let mut w = self.workspace(name, backend);
        let path = w.root.to_str().unwrap().to_owned();
        let out = w.run(
            self,
            &[
                "init",
                &path,
                "--name",
                "Legacy inert",
                "--agents",
                "Clippy,Eric",
                "--multiplexer",
                backend,
                "--opencode-command",
                "inert-provider 'literal ; $(touch forbidden)'",
                "--blank",
            ],
            None,
        );
        assert_eq!(out.0, 0, "{:?}", out);
        assert!(out.2.is_empty(), "init stderr: {:?}", out);
        assert!(w.records().is_empty());
        fs::write(w.root.join("prompts/clippy.start.txt"), UNICODE).unwrap();
        w.inode = fs::metadata(&w.root).unwrap().ino();
        w
    }
}
struct Workspace {
    root: PathBuf,
    home: PathBuf,
    caller: PathBuf,
    backend: String,
    env: BTreeMap<String, String>,
    bindings: Bindings,
    inode: u64,
}
impl Workspace {
    fn command(&self, args: &[String], input: bool) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_coven"));
        command
            .args(args)
            .env_clear()
            .envs(&self.env)
            .current_dir(&self.caller)
            .stdin(if input { Stdio::piped() } else { Stdio::null() })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        command
    }
    fn start(&self, suite: &mut Suite, args: &[String], input: bool) -> Process {
        suite.calls += 1;
        suite.descriptor_calls += 1;
        let route = if matches!(args[0].as_str(), "action" | "agent" | "checkpoint") {
            args[..2].join(" ")
        } else {
            args[0].clone()
        };
        *suite.routes.entry(route).or_default() += 1;
        let _descriptors = Descriptors::new();
        Process::spawn(&mut self.command(args, input))
    }
    fn argv(&self, route: &str, args: &[&str]) -> Vec<String> {
        route
            .split_whitespace()
            .map(String::from)
            .chain(std::iter::once(self.root.to_str().unwrap().into()))
            .chain(args.iter().map(|a| a.to_string()))
            .collect()
    }
    fn run(
        &self,
        suite: &mut Suite,
        args: &[&str],
        input: Option<&[u8]>,
    ) -> (i32, Vec<u8>, Vec<u8>) {
        let args: Vec<_> = args.iter().map(|a| a.to_string()).collect();
        let mut child = self.start(suite, &args, input.is_some());
        if let Some(input) = input {
            child.write(input);
        }
        child.finish()
    }
    fn route(&self, suite: &mut Suite, route: &str, args: &[&str]) -> (i32, Vec<u8>, Vec<u8>) {
        self.start(suite, &self.argv(route, args), false).finish()
    }
    fn control(&self, values: &[(&str, String)]) {
        let mut text = format!("workspace={}\n", self.root.display());
        for (k, v) in values {
            text.push_str(&format!("{k}={v}\n"));
        }
        fs::write(self.home.join("runtime-fixture-control"), text).unwrap();
        for name in [
            "runtime-fixture-entered",
            "runtime-fixture-release",
            "legacy-failure-counter",
        ] {
            let _ = fs::remove_file(self.home.join(name));
        }
    }
    fn release(&self) {
        fs::write(self.home.join("runtime-fixture-release"), b"").unwrap();
    }
    fn wait_barrier(&self) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !self.home.join("runtime-fixture-entered").exists() {
            assert!(
                Instant::now() < deadline,
                "backend never entered barrier {:?}",
                self.records()
            );
            thread::sleep(Duration::from_millis(10));
        }
    }
    fn records(&self) -> Vec<Value> {
        rows(&fs::read(self.home.join("runtime-fixture-calls.jsonl")).unwrap_or_default())
    }
    fn backend_files(&self) -> Files {
        files(&self.home)
    }
    fn contract(&self, records: &[Value], null: bool) {
        for row in records {
            assert_eq!(row["cwd"], self.caller.to_str().unwrap());
            assert_eq!(row["env"], json!(self.env));
            assert_eq!(row["inherited_fds"], json!([]));
            assert_eq!(row["workspace_lock_present"], true);
            assert_eq!(row["workspace_locked"], false);
            if null {
                assert_eq!(row["stdin_null"], true);
            }
        }
    }
    fn parity(&mut self, suite: &mut Suite, route: &str, args: &[&str], input: &[u8]) -> Vec<u8> {
        let (index, step) = suite.corpus["steps"]
            .as_array()
            .unwrap()
            .iter()
            .enumerate()
            .find(|(i, step)| !suite.used.contains(i) && step["case"] == suite.current)
            .map(|(i, s)| (i, s.clone()))
            .expect("uncaptured original parity call");
        assert_eq!(
            step["workspace"],
            self.root.file_name().unwrap().to_str().unwrap()
        );
        assert_eq!(step["backend"], self.backend);
        assert_eq!(step["route"], route);
        assert_eq!(step["args"], json!(args));
        assert_eq!(blob(&step["input"]), input);
        let before = files(&self.root);
        let backend_before = self.backend_files();
        let start = self.records().len();
        let mut child = self.start(suite, &self.argv(route, args), !input.is_empty());
        if !input.is_empty() {
            child.write(input);
        }
        let (code, out, err) = child.finish();
        let comparison = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let expected_before = frozen(&step["before"]);
            self.bindings.metadata(&expected_before, &before);
            self.bindings
                .workspace(&expected_before, &before, &self.root);
            self.bindings
                .backend(&frozen(&step["backend_before"]), &backend_before);
            assert_eq!(
                code,
                step["code"].as_i64().unwrap() as i32,
                "{route}: {}",
                String::from_utf8_lossy(&err)
            );
            let after = files(&self.root);
            let expected_after = frozen(&step["after"]);
            self.bindings.metadata(&expected_after, &after);
            self.bindings.workspace(&expected_after, &after, &self.root);
            self.bindings
                .backend(&frozen(&step["backend_after"]), &self.backend_files());
            assert_eq!(
                out,
                self.bindings.text(&blob(&step["stdout"])),
                "exact human output {route}"
            );
            assert_eq!(
                err,
                self.bindings.text(&blob(&step["stderr"])),
                "exact stderr {route}"
            );
            self.contract(&self.records()[start..], true);
            assert_eq!(
                fs::metadata(&self.root).unwrap().ino(),
                self.inode,
                "same canonical root/inode replay"
            );
        }));
        if let Err(error) = comparison {
            suite
                .failures
                .push((format!("{}: {route}", suite.current), panic_text(error)));
        }
        suite.backend_calls += self.records().len() - start;
        assert!(suite.used.insert(index));
        out
    }
    fn reject(&self, suite: &mut Suite, route: &str, args: &[&str]) {
        let before = self.records();
        let result = self.route(suite, route, args);
        assert_ne!(result.0, 0, "{route}: {:?}", result);
        assert_eq!(before, self.records(), "effect before rejection {route}");
    }
    fn enable(&self, suite: &mut Suite) {
        let result = self.route(suite, "action enable-runtime-launch", &["--json"]);
        assert_eq!(result.0, 0, "{:?}", result);
        assert!(result.2.is_empty(), "activation stderr: {:?}", result);
        assert_eq!(
            serde_json::from_slice::<Value>(&result.1).unwrap()["outcome"],
            "enabled"
        );
    }
    fn required_failure(&mut self, suite: &mut Suite, route: &str, args: &[&str]) {
        let failure = suite.corpus["failures"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["case"] == suite.current)
            .unwrap()
            .clone();
        let expected_argv: Vec<String> = failure["argv"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| String::from_utf8(self.bindings.text(s.as_str().unwrap().as_bytes())).unwrap())
            .collect();
        assert_eq!(expected_argv, self.argv(route, args));
        let before = files(&self.root);
        let expected_before = frozen(&failure["before"]);
        self.bindings.metadata(&expected_before, &before);
        self.bindings
            .workspace(&expected_before, &before, &self.root);
        self.bindings
            .backend(&frozen(&failure["backend_before"]), &self.backend_files());
        let result = self.route(suite, route, args);
        assert_ne!(result.0, 0, "{route}: {:?}", result);
        suite.required_failures += 1;
        let after = files(&self.root);
        let expected_after = frozen(&failure["after"]);
        self.bindings.metadata(&expected_after, &after);
        self.bindings.workspace(&expected_after, &after, &self.root);
        self.bindings
            .backend(&frozen(&failure["backend_after"]), &self.backend_files());
        // The original guards require nonzero and precise partial effects, not
        // Python's exception wording or a particular native error vocabulary.
        assert_ne!(failure["code"], 0);
        blob(&failure["stdout"]);
        blob(&failure["stderr"]);
    }
}

fn flow(suite: &mut Suite, backend: &str, command: &str) {
    let mut w = suite.initialized(&format!("flow-{backend}-{command}"), backend);
    if command == "canonical" {
        w.env.insert("COVEN_COMMAND".into(), "coven".into());
    }
    w.parity(suite, "plan", &[], b"");
    w.parity(suite, "up", &[], b"");
    let created = w.records();
    let scripts: Vec<_> = created
        .iter()
        .flat_map(|r| r["argv"].as_array().unwrap())
        .filter_map(Value::as_str)
        .filter(|s| s.contains("while true") || s.contains("sleep 5"))
        .collect();
    assert!(
        scripts.len() >= 5
            && scripts.iter().any(|s| s.contains("sleep 5"))
            && scripts.iter().any(|s| s.contains("$(touch forbidden)"))
    );
    assert!(!w.root.join("forbidden").exists() && !w.caller.join("forbidden").exists());
    w.parity(suite, "start", &[], b"");
    assert!(
        w.records()[created.len()..].iter().all(|r| r["argv"][0]
            == if backend == "tmux" {
                "has-session"
            } else {
                "workspace"
            }),
        "reuse unexpectedly creates topology"
    );
    for route in ["agent stop", "agent start", "agent restart"] {
        w.parity(suite, route, &["clippy"], b"");
    }
    fs::remove_file(w.root.join("prompts/eric.start.txt")).unwrap();
    w.parity(suite, "bootstrap", &[], b"");
    assert!(w.root.join("prompts/eric.start.txt").exists());
    for route in ["agent status", "standup"] {
        w.parity(suite, route, &[], b"");
    }
    w.parity(suite, "lead", &["set", "clippy", "--message", UNICODE], b"");
    w.parity(suite, "lead", &["show"], b"");
    w.parity(suite, "lead", &["clear"], b"");
    w.parity(suite, "console", &[], b"");
    w.parity(suite,"console",&[],b"help\nagents\nstandup\nlead clippy\nlead show\nlead clear\nclippy literal shortcut\nsend eric literal send\napprove plan-approval\n\nquit\n");
    w.parity(suite,"console",&[],b"approve plan-approval\ny\nsuggest final-review literal notes\nyes\nreview console-review\na\nquit\n");
    w.parity(suite, "restart", &[], b"");
    w.parity(suite, "up", &["--replace"], b"");
    w.parity(suite, "down", &[], b"");
    assert!(fs::read(w.home.join("legacy-topology")).unwrap().is_empty());
}

fn bootstrap_failure(suite: &mut Suite, backend: &str, operation: &str) {
    let mut w = suite.initialized(
        &format!("bootstrap-fail-{backend}-{}", operation.replace(' ', "-")),
        backend,
    );
    w.parity(suite, "up", &[], b"");
    w.control(&[("fail", operation.into())]);
    let start = w.records().len();
    let out = w.parity(suite, "bootstrap", &[], b"");
    assert!(String::from_utf8_lossy(&out).contains("Bootstrap prompts sent: 2"));
    let count = w.records()[start..]
        .iter()
        .filter(|r| {
            let a = r["argv"].as_array().unwrap();
            if backend == "tmux" {
                matches!(
                    a[0].as_str().unwrap(),
                    "load-buffer" | "paste-buffer" | "send-keys"
                )
            } else {
                a[0] == "pane" && matches!(a[1].as_str().unwrap(), "send-text" | "send-keys")
            }
        })
        .count();
    assert_eq!(count, if backend == "tmux" { 6 } else { 4 });
}
fn starts(row: &Value, operation: &str) -> bool {
    row["argv"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s.as_str().unwrap())
        .collect::<Vec<_>>()
        .join(" ")
        .starts_with(operation)
}
fn rollback(row: &Value) -> bool {
    starts(row, "kill-session") || starts(row, "workspace close")
}
fn creation_failure(suite: &mut Suite, backend: &str, operation: &str, nth: usize) {
    let mut w = suite.initialized(
        &format!(
            "create-fail-{backend}-{}-{nth}",
            operation.replace(' ', "-")
        ),
        backend,
    );
    w.control(&[("fail", operation.into()), ("fail_nth", nth.to_string())]);
    w.required_failure(suite, "up", &[]);
    let records = w.records();
    w.contract(&records, true);
    assert!(starts(records.last().unwrap(), operation));
    assert_eq!(records.iter().filter(|r| starts(r, operation)).count(), nth);
    assert!(!records.iter().any(rollback));
    if operation.contains("split") {
        assert!(
            !fs::read(w.home.join("legacy-topology")).unwrap().is_empty(),
            "partial topology rolled back"
        );
    }
}
fn unchecked_run(suite: &mut Suite) {
    let mut w = suite.initialized("unchecked-herdr-run", "herdr");
    w.control(&[("fail", "pane run".into())]);
    w.parity(suite, "up", &[], b"");
    assert_eq!(
        w.records().iter().filter(|r| starts(r, "pane run")).count(),
        6
    );
    w.parity(suite, "agent restart", &["clippy"], b"");
    w.parity(suite, "agent status", &[], b"");
}
fn agent_start_failure(suite: &mut Suite, backend: &str, nth: usize) {
    let mut w = suite.initialized(&format!("agent-start-fail-{backend}-{nth}"), backend);
    w.parity(suite, "up", &[], b"");
    w.parity(suite, "agent stop", &["clippy", "eric"], b"");
    let operation = if backend == "tmux" {
        "new-window"
    } else {
        "tab create"
    };
    w.control(&[("fail", operation.into()), ("fail_nth", nth.to_string())]);
    let start = w.records().len();
    w.required_failure(suite, "agent start", &["clippy", "eric"]);
    let records = w.records();
    let records = &records[start..];
    w.contract(records, true);
    assert!(starts(records.last().unwrap(), operation));
    assert_eq!(records.iter().filter(|r| starts(r, operation)).count(), nth);
    assert!(
        !records
            .iter()
            .any(|r| starts(r, "kill-window") || starts(r, "tab close"))
    );
    w.control(&[]);
    let status = w.parity(suite, "agent status", &[], b"");
    let status = String::from_utf8_lossy(&status);
    assert!(status.contains(&format!("Eric (eric): {backend}=stopped")));
    assert_eq!(
        status.contains(&format!("Clippy (clippy): {backend}=running")),
        nth == 2
    );
}
fn invalid_batches(suite: &mut Suite, backend: &str) {
    let mut w = suite.initialized(&format!("invalid-batches-{backend}"), backend);
    w.parity(suite, "plan", &[], b"");
    for route in ["agent start", "agent stop", "agent restart", "agent status"] {
        let snapshot = files(&w.root);
        w.reject(suite, route, &["clippy", "missing-late-agent"]);
        assert_eq!(files(&w.root), snapshot, "{route}");
    }
    let start = w.records().len();
    let result = w.route(suite, "agent start", &["clippy"]);
    assert_ne!(result.0, 0, "{:?}", result);
    let records = w.records();
    w.contract(&records[start..], true);
    assert!(records[start..].iter().all(|r| if backend == "tmux" {
        starts(r, "list-panes") || starts(r, "has-session")
    } else {
        starts(r, "workspace list")
    }));
    let missing = w.root.join("prompts/clippy.start.txt");
    fs::remove_file(&missing).unwrap();
    fs::write(
        w.root.join("prompts/eric.start.txt"),
        b"invalid late UTF-8 \xff",
    )
    .unwrap();
    w.reject(suite, "bootstrap", &[]);
    assert!(
        !missing.exists(),
        "earlier missing prompt created before batch validation"
    );
    assert!(fs::read(w.home.join("legacy-topology")).unwrap().is_empty());
}
fn partial_reuse(suite: &mut Suite, backend: &str) {
    let mut w = suite.initialized(&format!("partial-reuse-{backend}"), backend);
    w.parity(suite, "up", &[], b"");
    w.parity(suite, "agent stop", &["eric"], b"");
    let before = fs::read(w.home.join("legacy-topology")).unwrap();
    w.parity(suite, "up", &[], b"");
    assert_eq!(fs::read(w.home.join("legacy-topology")).unwrap(), before);
    let out = w.parity(suite, "bootstrap", &[], b"");
    let out = String::from_utf8_lossy(&out);
    assert!(
        out.contains("No running agent pane found for: eric")
            && out.contains("Bootstrap prompts sent: 1")
    );
    w.parity(suite, "up", &["--replace"], b"");
    assert!(String::from_utf8_lossy(&w.parity(suite, "agent status", &[], b"")).contains("eric"));
}
fn authority(suite: &mut Suite, backend: &str, malformed: bool) {
    let mut w = suite.initialized(
        &format!(
            "authority-{backend}-{}",
            if malformed { "True" } else { "False" }
        ),
        backend,
    );
    w.parity(suite, "up", &[], b"");
    w.enable(suite);
    if malformed {
        fs::write(w.root.join(CONTROL), b"{\"invalid\":true}\n").unwrap();
    }
    let records = w.records();
    for route in [
        "plan",
        "up",
        "restart",
        "bootstrap",
        "agent start",
        "agent stop",
        "agent restart",
    ] {
        w.reject(
            suite,
            route,
            if route.starts_with("agent") {
                &["clippy"]
            } else {
                &[]
            },
        );
    }
    if !malformed {
        for route in ["agent status", "standup"] {
            assert!(
                String::from_utf8_lossy(&w.parity(suite, route, &[], b"")).contains("unverified")
            );
        }
        let result = w.route(
            suite,
            "lead",
            &["set", "clippy", "--message", "metadata only"],
        );
        assert_eq!(result.0, 0, "{:?}", result);
        assert!(
            result.2.is_empty(),
            "metadata-only lead stderr: {:?}",
            result
        );
        assert_eq!(
            serde_json::from_slice::<Value>(&fs::read(w.root.join("state/lead.json")).unwrap())
                .unwrap()["agent"],
            "clippy"
        );
        w.parity(suite, "lead", &["show"], b"");
        w.parity(suite, "lead", &["clear"], b"");
    } else {
        for route in ["agent status", "standup"] {
            w.reject(suite, route, &[]);
        }
    }
    assert_eq!(
        w.records(),
        records,
        "authority blocked effects reached backend"
    );
}
fn drains(suite: &mut Suite, backend: &str, route: &str) {
    let mut w = suite.initialized(
        &format!("drain-{backend}-{}", route.replace(' ', "-")),
        backend,
    );
    w.parity(suite, "up", &[], b"");
    if route == "agent start" {
        w.parity(suite, "agent stop", &["clippy"], b"");
    } else if route == "up" {
        w.parity(suite, "down", &[], b"");
    }
    let barrier = match (backend, route) {
        ("tmux", "bootstrap") => "load-buffer",
        (_, "bootstrap") => "pane send-text",
        ("tmux", "agent start") => "new-window",
        ("tmux", _) => "new-session",
        (_, "agent start") => "tab create",
        _ => "workspace create",
    };
    w.control(&[("barrier", barrier.into())]);
    let args: &[&str] = if route == "agent start" {
        &["clippy"]
    } else {
        &[]
    };
    let mut child = w.start(suite, &w.argv(route, args), false);
    w.wait_barrier();
    let mut activation = w.start(
        suite,
        &w.argv("action enable-runtime-launch", &["--json"]),
        false,
    );
    thread::sleep(Duration::from_millis(200));
    assert!(activation.running() && !w.root.join(CONTROL).exists());
    let result = w.route(suite, "goal", &["workspace writer while activation drains"]);
    assert_eq!(result.0, 0, "{:?}", result);
    assert!(result.2.is_empty(), "writer stderr: {:?}", result);
    assert!(child.running());
    w.release();
    let result = child.finish();
    assert_eq!(result.0, 0, "{:?}", result);
    let enabled = activation.finish();
    assert_eq!(enabled.0, 0, "{:?}", enabled);
    assert_eq!(
        serde_json::from_slice::<Value>(&enabled.1).unwrap()["outcome"],
        "enabled"
    );
    w.contract(&w.records(), true);
    w.reject(suite, route, args);
}
fn descriptor_negative_control(suite: &mut Suite) {
    let w = suite.initialized("fixture-negative-control", "tmux");
    let descriptors = Descriptors::new();
    let mut command = Command::new(suite.bin.join("tmux"));
    command
        .args(["has-session", "-t", "absent"])
        .env_clear()
        .envs(&w.env)
        .current_dir(&w.caller)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let result = Process::spawn(&mut command).finish();
    assert_eq!(result.0, 1);
    let records = w.records();
    assert_eq!(records[0]["inherited_fds"], json!(descriptors.numbers()));
    assert_eq!(records[0]["stdio_null"], json!([true, false, false]));
}
fn console_cas(suite: &mut Suite, backend: &str) {
    let mut w = suite.initialized(&format!("console-cas-{backend}"), backend);
    w.parity(suite, "up", &[], b"");
    let target = w.root.join("checkpoints/plan-approval.md");
    let before = fs::read(&target).unwrap();
    let revision = snapshot("plan-approval", &before);
    let records = w.records();
    let mut child = w.start(suite, &w.argv("console", &[]), true);
    child.write(b"approve plan-approval\n");
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let displayed = child.stdout.lock().unwrap().clone();
        if displayed.windows(8).any(|p| p == b"[y/N] > ") {
            assert!(String::from_utf8_lossy(&displayed).contains(&revision));
            break;
        }
        assert!(
            Instant::now() < deadline && child.running(),
            "console exited before confirmation {:?}",
            displayed
        );
        thread::sleep(Duration::from_millis(10));
    }
    let mut changed = before;
    changed.extend_from_slice(b"\nExternal editor changed the reviewed scope.\n");
    fs::write(&target, &changed).unwrap();
    child.write(b"yes\nquit\n");
    let result = child.finish();
    assert_eq!(result.0, 1, "{:?}", result);
    let err = String::from_utf8_lossy(&result.2).to_lowercase();
    assert!(err.contains("stale") && err.contains("no retry"));
    assert_eq!(fs::read(&target).unwrap(), changed);
    assert_ne!(snapshot("plan-approval", &changed), revision);
    assert_eq!(w.records(), records, "stale decision notified a runtime");
}
fn tty_attach(suite: &mut Suite, in_tmux: bool, mask: i32) {
    let mut w = suite.initialized(
        &format!("tty-{}-{mask}", if in_tmux { "True" } else { "False" }),
        "tmux",
    );
    w.parity(suite, "up", &[], b"");
    if in_tmux {
        w.env
            .insert("TMUX".into(), "fixture-not-a-real-session".into());
    }
    let operation = if in_tmux {
        "switch-client"
    } else {
        "attach-session"
    };
    w.control(&[("barrier", operation.into())]);
    let (mut master, mut slave) = (-1, -1);
    assert_eq!(
        unsafe {
            libc::openpty(
                &mut master,
                &mut slave,
                std::ptr::null_mut(),
                std::ptr::null(),
                std::ptr::null(),
            )
        },
        0
    );
    let _master = unsafe { File::from_raw_fd(master) };
    let slave = unsafe { File::from_raw_fd(slave) };
    // The unused master/slave must not themselves escape into the CLI/backend.
    for fd in [master, slave.as_raw_fd()] {
        assert_eq!(
            unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) },
            0
        );
    }
    let start = w.records().len();
    let mut command = w.command(&w.argv("up", &[]), false);
    if mask & 1 != 0 {
        command.stdin(Stdio::from(slave.try_clone().unwrap()));
    }
    if mask & 2 != 0 {
        command.stdout(Stdio::from(slave.try_clone().unwrap()));
    }
    if mask & 4 != 0 {
        command.stderr(Stdio::from(slave.try_clone().unwrap()));
    }
    let descriptors = Descriptors::new();
    let mut child = Process::spawn(&mut command);
    drop(descriptors);
    drop(slave);
    suite.calls += 1;
    suite.descriptor_calls += 1;
    *suite.routes.entry("up".into()).or_default() += 1;
    let mut activation = if mask & 3 == 3 {
        w.wait_barrier();
        let mut activation = w.start(
            suite,
            &w.argv("action enable-runtime-launch", &["--json"]),
            false,
        );
        thread::sleep(Duration::from_millis(200));
        assert!(activation.running() && !w.root.join(CONTROL).exists());
        let result = w.route(suite, "goal", &["writer during foreground attach"]);
        assert_eq!(result.0, 0, "{:?}", result);
        assert!(
            result.2.is_empty(),
            "foreground writer stderr: {:?}",
            result
        );
        Some(activation)
    } else {
        None
    };
    w.release();
    let result = child.finish();
    assert_eq!(result.0, 0, "{:?}", result);
    if let Some(ref mut activation) = activation {
        let result = activation.finish();
        assert_eq!(result.0, 0, "{:?}", result);
    }
    let records = w.records();
    let records = &records[start..];
    let attaches: Vec<_> = records
        .iter()
        .filter(|r| starts(r, "attach-session") || starts(r, "switch-client"))
        .collect();
    assert_eq!(
        attaches.len(),
        if mask & 3 == 3 { 1 } else { 0 },
        "mask={mask}: {records:?}"
    );
    w.contract(records, false);
    if let Some(attach) = attaches.first() {
        assert_eq!(
            attach["ttys"],
            json!([mask & 1 != 0, mask & 2 != 0, mask & 4 != 0])
        );
        assert_eq!(attach["argv"][0], operation);
    }
}

pub fn run() {
    let cache = std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").unwrap()).join(".cache"))
        .join("agent-test-runs");
    assert!(cache.is_dir());
    let cache = cache.canonicalize().unwrap();
    assert!(!cache.starts_with("/tmp") && !cache.starts_with("/dev/shm"));
    use std::os::unix::ffi::OsStrExt;
    let path = std::ffi::CString::new(cache.as_os_str().as_bytes()).unwrap();
    let mut space = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    assert_eq!(
        unsafe { libc::statvfs(path.as_ptr(), space.as_mut_ptr()) },
        0
    );
    let space = unsafe { space.assume_init() };
    assert!(
        (space.f_bavail as u128) * (space.f_frsize as u128) > 128 * 1024 * 1024,
        "insufficient fixture space"
    );
    #[cfg(target_os = "linux")]
    {
        let mut stat = std::mem::MaybeUninit::<libc::statfs>::uninit();
        assert_eq!(unsafe { libc::statfs(path.as_ptr(), stat.as_mut_ptr()) }, 0);
        let kind = unsafe { stat.assume_init() }.f_type as u64;
        assert!(
            !matches!(kind, 0x01021994 | 0x858458f6),
            "RAM-backed fixture cache"
        );
    }
    #[cfg(target_os = "macos")]
    {
        let mut stat = std::mem::MaybeUninit::<libc::statfs>::uninit();
        assert_eq!(unsafe { libc::statfs(path.as_ptr(), stat.as_mut_ptr()) }, 0);
        let stat = unsafe { stat.assume_init() };
        let kind = unsafe { std::ffi::CStr::from_ptr(stat.f_fstypename.as_ptr()) }
            .to_str()
            .unwrap();
        assert!(!matches!(kind, "tmpfs" | "ramfs" | "mfs"));
    }
    let temporary = tempfile::Builder::new()
        .prefix("native-lifecycle-legacy-")
        .tempdir_in(&cache)
        .unwrap();
    let root = temporary.path().canonicalize().unwrap();
    descendant_pipe_deadline(&root);
    let fixture = root.join("legacy-backend-fixture");
    let mut compiler = Command::new("rustc");
    compiler
        .args(["--edition=2024", "-O"])
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/support/legacy_backend_fixture.rs"))
        .arg("-o")
        .arg(&fixture)
        .env("TMPDIR", &root)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let compiled = Process::spawn(&mut compiler).finish();
    assert!(compiled.0 == 0, "{}", String::from_utf8_lossy(&compiled.2));
    let mut suite = Suite::new(&root, &fixture);
    suite.case("descriptor-negative-control", descriptor_negative_control);
    for backend in ["tmux", "herdr"] {
        for command in ["absolute", "canonical"] {
            suite.case(&format!("flow-{backend}-{command}"), |s| {
                flow(s, backend, command)
            });
        }
        let operations: &[&str] = if backend == "tmux" {
            &["load-buffer", "paste-buffer", "send-keys"]
        } else {
            &["pane send-text", "pane send-keys"]
        };
        for operation in operations {
            suite.case(&format!("bootstrap-nonzero-{backend}-{operation}"), |s| {
                bootstrap_failure(s, backend, operation)
            });
        }
        let first = if backend == "tmux" {
            "new-session"
        } else {
            "workspace create"
        };
        let split = if backend == "tmux" {
            "split-window"
        } else {
            "pane split"
        };
        for (operation, nth) in [(first, 1), (split, 1), (split, 3)] {
            suite.case(
                &format!("required-failure-{backend}-{operation}-{nth}"),
                |s| creation_failure(s, backend, operation, nth),
            );
        }
        for nth in [1, 2] {
            suite.case(&format!("agent-start-failure-{backend}-{nth}"), |s| {
                agent_start_failure(s, backend, nth)
            });
        }
        suite.case(&format!("invalid-batches-{backend}"), |s| {
            invalid_batches(s, backend)
        });
        suite.case(&format!("partial-reuse-{backend}"), |s| {
            partial_reuse(s, backend)
        });
        suite.case(&format!("console-display-cas-{backend}"), |s| {
            console_cas(s, backend)
        });
        for malformed in [false, true] {
            suite.case(
                &format!(
                    "authority-{backend}-{}",
                    if malformed { "True" } else { "False" }
                ),
                |s| authority(s, backend, malformed),
            );
        }
        for route in ["agent start", "bootstrap", "up"] {
            suite.case(&format!("drain-{backend}-{route}"), |s| {
                drains(s, backend, route)
            });
        }
    }
    suite.case("unchecked-herdr-run", unchecked_run);
    for in_tmux in [false, true] {
        for mask in 0..8 {
            suite.case(
                &format!("tty-{}-{mask}", if in_tmux { "True" } else { "False" }),
                |s| tty_attach(s, in_tmux, mask),
            );
        }
    }
    assert_eq!(suite.attempted.len(), 53);
    for route in [
        "standup",
        "console",
        "lead",
        "bootstrap",
        "agent status",
        "agent start",
        "agent stop",
        "agent restart",
        "plan",
        "up",
        "start",
        "restart",
    ] {
        assert!(
            suite.routes.contains_key(route),
            "missing original route {route}"
        );
    }
    assert_eq!(suite.calls, suite.descriptor_calls);
    println!(
        "{}",
        json!({"case_count":suite.completed.len(),"attempted_cases":suite.attempted.len(),"failed_cases":suite.attempted.len()-suite.completed.len(),"cases":suite.completed,"oracle_transitions":suite.used.len(),"native_cli_calls":suite.calls,"inherited_fd_cli_calls":suite.descriptor_calls,"parity_backend_calls":suite.backend_calls,"routes":suite.routes,"limitations":["scripts are data; delayed senders not fenced by legacy admission","60s timeout/no-retry and >61s foreground lifetime remain platform unit tests","inert TTYs are not real tmux/Herdr/provider qualification","legacy Python is historical-only"]})
    );
    assert!(
        suite.failures.is_empty(),
        "native lifecycle failures: {:#?}",
        suite.failures
    );
    assert_eq!(suite.completed.len(), 53);
    assert_eq!(suite.used.len(), 151);
    assert_eq!(suite.required_failures, 10);
    drop(suite);
    temporary.close().expect("remove exact owned lifecycle run");
}
