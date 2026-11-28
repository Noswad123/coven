//! Bounded, owned test children and an independent implementation of flock.
//! No production storage code is used by the independent contender.
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    os::unix::{fs::OpenOptionsExt, io::AsRawFd, process::CommandExt},
    path::Path,
    process::{Child, ChildStdin, ChildStdout, Command, ExitStatus, Stdio},
    thread,
    time::{Duration, Instant},
};

const TIMEOUT: Duration = Duration::from_secs(10);

pub struct RunDirectory(Option<tempfile::TempDir>);

impl RunDirectory {
    pub fn path(&self) -> &Path {
        self.0.as_ref().unwrap().path()
    }
}

impl Drop for RunDirectory {
    fn drop(&mut self) {
        let directory = self.0.take().unwrap();
        let path = directory.path().to_owned();
        if let Err(error) = directory.close() {
            if thread::panicking() {
                eprintln!(
                    "integration task directory cleanup failed at {}: {error}",
                    path.display()
                );
            } else {
                panic!(
                    "integration task directory cleanup failed at {}: {error}",
                    path.display()
                );
            }
        }
    }
}

pub fn tempdir() -> RunDirectory {
    // Respect the parent gate's existing scratch root without touching HOME or
    // XDG caches. Without an explicit root, avoid the OS's possibly RAM-backed
    // default and use the disk-checked agent cache instead.
    let base = match std::env::var_os("TMPDIR").filter(|path| !path.is_empty()) {
        Some(path) => std::path::PathBuf::from(path),
        None => {
            let cache = std::env::var_os("XDG_CACHE_HOME")
                .filter(|path| !path.is_empty())
                .map(std::path::PathBuf::from)
                .unwrap_or_else(|| {
                    std::path::PathBuf::from(std::env::var_os("HOME").expect("test cache HOME"))
                        .join(".cache")
                })
                .join("agent-test-runs");
            fs::create_dir_all(&cache).unwrap();
            cache
        }
    };
    let base = base.canonicalize().unwrap();
    #[cfg(target_os = "linux")]
    {
        use std::{ffi::CString, mem::MaybeUninit, os::unix::ffi::OsStrExt};
        let path = CString::new(base.as_os_str().as_bytes()).unwrap();
        let mut stat = MaybeUninit::<libc::statfs>::uninit();
        assert_eq!(unsafe { libc::statfs(path.as_ptr(), stat.as_mut_ptr()) }, 0);
        let stat = unsafe { stat.assume_init() };
        assert_ne!(stat.f_type, libc::TMPFS_MAGIC, "test scratch is RAM-backed");
        assert_ne!(
            stat.f_type as u32, 0x8584_58f6,
            "test scratch is RAM-backed"
        );
        assert!(
            u128::from(stat.f_bavail) * stat.f_bsize as u128 > 64 * 1024 * 1024,
            "insufficient test scratch space"
        );
    }
    RunDirectory(Some(
        tempfile::Builder::new()
            .prefix("integration_tasks_")
            .tempdir_in(base)
            .unwrap(),
    ))
}

pub fn independent_lock(root: &Path) -> Option<File> {
    fs::create_dir_all(root.join("state")).unwrap();
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(root.join("state/.workspace.lock"))
        .unwrap();
    loop {
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
            return Some(file);
        }
        let error = io::Error::last_os_error();
        if error.kind() == io::ErrorKind::Interrupted {
            continue;
        }
        assert_eq!(error.kind(), io::ErrorKind::WouldBlock, "flock: {error}");
        return None;
    }
}

pub fn announce(line: &str) {
    // libtest may write a test-name prefix without a newline in serial mode.
    println!("\n{line}");
    io::stdout().flush().unwrap();
}

pub struct Probe {
    child: Child,
    input: Option<ChildStdin>,
    output: ChildStdout,
    pending: Vec<u8>,
    transcript: Vec<u8>,
}

impl Probe {
    pub fn spawn(entry: &str, variable: &str, root: &Path, independent: bool) -> Self {
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", entry, "--nocapture", "--test-threads=1"])
            .env(variable, root)
            .env(
                "COVEN_INTEGRATION_TASKS_INDEPENDENT",
                if independent { "1" } else { "0" },
            )
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .process_group(0)
            .spawn()
            .unwrap();
        Self {
            input: child.stdin.take(),
            output: child.stdout.take().unwrap(),
            child,
            pending: Vec::new(),
            transcript: Vec::new(),
        }
    }

    pub fn ready(&mut self, wanted: &str) {
        let deadline = Instant::now() + TIMEOUT;
        loop {
            while let Some(end) = self.pending.iter().position(|byte| *byte == b'\n') {
                let line: Vec<_> = self.pending.drain(..=end).collect();
                if line.strip_suffix(b"\n").unwrap() == wanted.as_bytes() {
                    return;
                }
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            assert!(
                !remaining.is_zero(),
                "probe timeout waiting for {wanted}: {:?}",
                String::from_utf8_lossy(&self.transcript)
            );
            let mut descriptor = libc::pollfd {
                fd: self.output.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            let result =
                unsafe { libc::poll(&mut descriptor, 1, remaining.as_millis().max(1) as i32) };
            if result < 0 && io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                continue;
            }
            assert!(
                result > 0,
                "probe poll failed/timed out waiting for {wanted}"
            );
            let mut buffer = [0; 4096];
            let count = self.output.read(&mut buffer).unwrap();
            assert!(
                count > 0,
                "probe exited waiting for {wanted}: {:?}",
                String::from_utf8_lossy(&self.transcript)
            );
            self.pending.extend_from_slice(&buffer[..count]);
            self.transcript.extend_from_slice(&buffer[..count]);
            assert!(self.transcript.len() <= 65536, "unbounded probe output");
        }
    }

    pub fn send(&mut self, line: &str) {
        writeln!(self.input.as_mut().unwrap(), "{line}").unwrap();
        self.input.as_mut().unwrap().flush().unwrap();
    }

    pub fn finish(mut self) {
        self.input.take();
        let deadline = Instant::now() + TIMEOUT;
        loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                assert!(status.success(), "probe failed: {status}");
                return;
            }
            assert!(Instant::now() < deadline, "probe exit timeout");
            thread::sleep(Duration::from_millis(5));
        }
    }

    pub fn kill_and_reap(&mut self) -> io::Result<ExitStatus> {
        let result = unsafe { libc::kill(-(self.child.id() as i32), libc::SIGKILL) };
        if result != 0 {
            let error = io::Error::last_os_error();
            if error.raw_os_error() != Some(libc::ESRCH) {
                self.child.kill()?;
            }
        }
        self.child.wait()
    }
}

impl Drop for Probe {
    fn drop(&mut self) {
        if self.child.try_wait().ok().flatten().is_none() {
            // Every child is a freshly exec'd test process in its own group.
            if let Err(error) = self.kill_and_reap() {
                if thread::panicking() {
                    eprintln!("integration task probe cleanup failed: {error}");
                } else {
                    panic!("integration task probe cleanup failed: {error}");
                }
            }
        }
    }
}
