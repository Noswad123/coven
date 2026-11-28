//! Bounded command completion includes both leader exit and pipe EOF.
use std::{
    io::{self, Read},
    os::{fd::AsRawFd, unix::process::CommandExt},
    process::{Child, ChildStderr, ChildStdout, Command, ExitStatus, Stdio},
    time::{Duration, Instant},
};

pub struct Process {
    pub child: Child,
    stdout: Option<ChildStdout>,
    stderr: Option<ChildStderr>,
    out: Vec<u8>,
    err: Vec<u8>,
    limit: usize,
    interrupt: fn(),
    owns_group: bool,
}

impl Process {
    pub fn start(command: &mut Command, interrupt: fn()) -> Self {
        Self::bounded(command, 2 * 1024 * 1024, interrupt)
    }

    pub fn bounded(command: &mut Command, limit: usize, interrupt: fn()) -> Self {
        interrupt();
        command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .process_group(0);
        let mut process = Self {
            child: command.spawn().unwrap(),
            stdout: None,
            stderr: None,
            out: Vec::new(),
            err: Vec::new(),
            limit,
            interrupt,
            owns_group: true,
        };
        process.stdout = process.child.stdout.take();
        process.stderr = process.child.stderr.take();
        for fd in [
            process.stdout.as_ref().unwrap().as_raw_fd(),
            process.stderr.as_ref().unwrap().as_raw_fd(),
        ] {
            let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
            assert!(flags >= 0);
            assert_eq!(
                unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) },
                0
            );
        }
        process
    }

    fn drain<T: Read>(
        pipe: &mut Option<T>,
        output: &mut Vec<u8>,
        limit: usize,
        deadline: Instant,
    ) -> io::Result<()> {
        let mut buffer = [0; 8192];
        while let Some(stream) = pipe.as_mut() {
            if Instant::now() >= deadline {
                break;
            }
            let capacity = buffer.len().min(limit.saturating_sub(output.len()) + 1);
            match stream.read(&mut buffer[..capacity]) {
                Ok(0) => {
                    *pipe = None;
                    break;
                }
                Ok(count) => {
                    output.extend_from_slice(&buffer[..count]);
                    if output.len() > limit {
                        return Err(io::Error::other("owned process output limit"));
                    }
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }

    pub fn until(&mut self, deadline: Instant) -> Option<(ExitStatus, Vec<u8>, Vec<u8>)> {
        loop {
            (self.interrupt)();
            if Instant::now() >= deadline {
                self.stop();
                return None;
            }
            Self::drain(&mut self.stdout, &mut self.out, self.limit, deadline).unwrap();
            Self::drain(&mut self.stderr, &mut self.err, self.limit, deadline).unwrap();
            if Instant::now() >= deadline {
                self.stop();
                return None;
            }
            let status = self.child.try_wait().unwrap();
            if let Some(status) = status {
                if self.stdout.is_none() && self.stderr.is_none() {
                    self.stop();
                    return Some((
                        status,
                        std::mem::take(&mut self.out),
                        std::mem::take(&mut self.err),
                    ));
                }
            }
            if Instant::now() >= deadline {
                self.stop();
                return None;
            }
            std::thread::sleep(
                Duration::from_millis(5).min(deadline.saturating_duration_since(Instant::now())),
            );
        }
    }

    pub fn finish(&mut self, seconds: u64) -> (i32, Vec<u8>, Vec<u8>) {
        let (status, out, err) = self
            .until(Instant::now() + Duration::from_secs(seconds))
            .expect("owned process leader/pipe deadline exceeded");
        (status.code().unwrap_or(-1), out, err)
    }

    fn stop(&mut self) {
        // Reaping the leader does not release ownership of its process group:
        // a descendant can still hold stdout/stderr (or run without either).
        if self.owns_group {
            let result = unsafe { libc::kill(-(self.child.id() as libc::pid_t), libc::SIGKILL) };
            if result != 0 && io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH) {
                eprintln!("owned process group cleanup failed: {}", self.child.id());
            }
            self.owns_group = false;
        }
        // No reader threads exist to join, including when a holder escaped the
        // group. Closing our read ends is bounded even in that failure case.
        self.stdout.take();
        self.stderr.take();
        if let Err(error) = self.child.wait() {
            eprintln!("owned process reap failed: {error}");
        }
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(target_os = "linux")]
pub fn descendant_pipe_regression(entry: &str, temporary: &std::path::Path, interrupt: fn()) {
    // Adopt only this fixture's orphan, then restore the caller's disposition.
    // waitpid is scoped to its owned group, never to unrelated test children.
    struct Reaper {
        previous: libc::c_int,
        group: Option<libc::pid_t>,
    }
    impl Reaper {
        fn reap(&mut self) -> usize {
            let Some(group) = self.group.take() else {
                return 0;
            };
            unsafe {
                libc::kill(-group, libc::SIGKILL);
            }
            let deadline = Instant::now() + Duration::from_secs(2);
            let mut count = 0;
            loop {
                let mut status = 0;
                let result = unsafe { libc::waitpid(-group, &mut status, libc::WNOHANG) };
                if result > 0 {
                    assert!(libc::WIFSIGNALED(status));
                    assert_eq!(libc::WTERMSIG(status), libc::SIGKILL);
                    count += 1;
                } else if result < 0
                    && io::Error::last_os_error().raw_os_error() == Some(libc::ECHILD)
                {
                    return count;
                } else {
                    assert!(
                        Instant::now() < deadline,
                        "owned pipe descendant reap deadline"
                    );
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
        }
    }
    impl Drop for Reaper {
        fn drop(&mut self) {
            self.reap();
            assert_eq!(
                unsafe { libc::prctl(libc::PR_SET_CHILD_SUBREAPER, self.previous) },
                0
            );
        }
    }
    let mut previous = 0;
    assert_eq!(
        unsafe {
            libc::prctl(
                libc::PR_GET_CHILD_SUBREAPER,
                &mut previous as *mut libc::c_int,
            )
        },
        0
    );
    let mut reaper = Reaper {
        previous,
        group: None,
    };
    assert_eq!(unsafe { libc::prctl(libc::PR_SET_CHILD_SUBREAPER, 1) }, 0);
    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .args(["--exact", entry, "--ignored", "--nocapture"])
        .env_clear()
        .env("COVEN_OBSERVATION_PIPE_FIXTURE", "hold")
        .env("TMPDIR", temporary);
    let mut child = Process::start(&mut command, interrupt);
    reaper.group = Some(child.child.id() as libc::pid_t);
    let started = Instant::now();
    let leader = loop {
        interrupt();
        if let Some(status) = child.child.try_wait().unwrap() {
            break status;
        }
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "pipe fixture leader failed to exit"
        );
        std::thread::sleep(Duration::from_millis(5));
    };
    assert!(leader.success());
    let drain_started = Instant::now();
    assert!(
        child
            .until(drain_started + Duration::from_millis(200))
            .is_none(),
        "inherited pipe must outlive its reaped leader"
    );
    assert!(drain_started.elapsed() < Duration::from_secs(2));
    drop(child);
    assert_eq!(
        reaper.reap(),
        1,
        "pipe-holding descendant must be killed and reaped"
    );
}

#[test]
#[ignore = "inert pipe-holder entry; exercised by its owning integration parent"]
#[cfg(target_os = "linux")]
fn descendant_pipe_entry() {
    assert_eq!(
        std::env::var("COVEN_OBSERVATION_PIPE_FIXTURE").as_deref(),
        Ok("hold")
    );
    let child = unsafe { libc::fork() };
    assert!(child >= 0);
    if child == 0 {
        // Only async-signal-safe operations in the post-fork descendant.
        // Also bound its lifetime if the parent is forcibly killed before Drop.
        unsafe {
            libc::alarm(10);
        }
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
