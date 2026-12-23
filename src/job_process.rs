//! Linux foreground transport. Local process-group cleanup says nothing about
//! an upstream standalone server that starts its own session, or remote work.
use serde::Serialize;
use std::{
    ffi::OsString,
    fs::File,
    io::{self, Read, Write},
    os::{
        fd::{AsRawFd, OwnedFd},
        unix::process::CommandExt,
    },
    path::PathBuf,
    process::{Child, Command, Stdio},
    sync::{
        Mutex, MutexGuard,
        atomic::{AtomicI32, Ordering},
    },
    time::{Duration, Instant},
};

pub(crate) struct Request {
    pub executable: PathBuf,
    pub arguments: Vec<OsString>,
    pub job_context: Option<OsString>,
    pub cwd: PathBuf,
    pub prompt: Vec<u8>,
    pub timeout: Duration,
    pub max_output_bytes: usize,
}

#[derive(Clone, Copy, Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Status {
    Exited,
    Timeout,
    Cancelled,
    OutputLimit,
    SpawnError,
    CaptureError,
}

#[derive(Debug, Serialize)]
pub(crate) struct Outcome {
    pub status: Status,
    pub exit_code: Option<i32>,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub output_complete: bool,
    pub child_reaped: bool,
    pub local_group_absent: bool,
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum TransportProgress {
    Started,
    Elapsed(Duration),
}

struct RateLimiter {
    next: Duration,
}

impl RateLimiter {
    fn new() -> Self {
        Self {
            next: Duration::from_secs(5),
        }
    }

    fn due(&mut self, elapsed: Duration) -> bool {
        if elapsed < self.next {
            return false;
        }
        // Schedule from this emission, not missed ticks: never catch up in bursts.
        self.next = elapsed.saturating_add(Duration::from_secs(5));
        true
    }
}

static RUN: Mutex<()> = Mutex::new(());
static CANCEL: AtomicI32 = AtomicI32::new(0);
const GRACE: Duration = Duration::from_secs(2);
const FINAL_WAIT: Duration = Duration::from_secs(1);
const JOB_CONTEXT_ENV: &str = "COVEN_JOB_CONTEXT";

extern "C" fn cancel(signal: libc::c_int) {
    latch_cancel(&CANCEL, signal);
}

fn latch_cancel(latch: &AtomicI32, signal: i32) {
    let _ = latch.compare_exchange(0, signal, Ordering::Relaxed, Ordering::Relaxed);
}

struct Signals {
    int: libc::sigaction,
    term: libc::sigaction,
}

impl Signals {
    fn install() -> io::Result<Self> {
        CANCEL.store(0, Ordering::Relaxed);
        let mut action = unsafe { std::mem::zeroed::<libc::sigaction>() };
        action.sa_sigaction = cancel as *const () as usize;
        unsafe { libc::sigemptyset(&mut action.sa_mask) };
        let mut int = unsafe { std::mem::zeroed() };
        let mut term = unsafe { std::mem::zeroed() };
        if unsafe { libc::sigaction(libc::SIGINT, &action, &mut int) } != 0 {
            return Err(io::Error::last_os_error());
        }
        if unsafe { libc::sigaction(libc::SIGTERM, &action, &mut term) } != 0 {
            let error = io::Error::last_os_error();
            unsafe { libc::sigaction(libc::SIGINT, &int, std::ptr::null_mut()) };
            return Err(error);
        }
        Ok(Self { int, term })
    }
}

impl Drop for Signals {
    fn drop(&mut self) {
        unsafe {
            libc::sigaction(libc::SIGTERM, &self.term, std::ptr::null_mut());
            libc::sigaction(libc::SIGINT, &self.int, std::ptr::null_mut());
        }
    }
}

/// One process-wide owner of foreground cancellation and child-reaping policy.
/// Keep this lease for the entire workflow, including gaps between phases.
/// The embedding application must not reap owned children or change SIGCHLD.
pub(crate) struct SignalLease {
    // Restore dispositions before releasing the mutex (fields drop in order).
    _signals: Signals,
    _exclusive: MutexGuard<'static, ()>,
}

pub(crate) fn acquire_signal_lease() -> Option<SignalLease> {
    let exclusive = RUN.try_lock().ok()?;
    let mut disposition = unsafe { std::mem::zeroed::<libc::sigaction>() };
    if unsafe { libc::sigaction(libc::SIGCHLD, std::ptr::null(), &mut disposition) } != 0
        || disposition.sa_sigaction != libc::SIG_DFL
        || disposition.sa_flags & libc::SA_NOCLDWAIT != 0
    {
        return None;
    }
    Some(SignalLease {
        _signals: Signals::install().ok()?,
        _exclusive: exclusive,
    })
}

impl SignalLease {
    pub(crate) fn cancelled(&self) -> bool {
        CANCEL.load(Ordering::Relaxed) != 0
    }

    /// Latch an accepted active cancellation; signaling remains with the owner.
    pub(crate) fn request_cancel(&self) {
        latch_cancel(&CANCEL, libc::SIGINT);
    }
}

struct OwnedChild {
    child: Child,
    // Only valid with default SIGCHLD and no competing in-process reaper.
    anchored: bool,
}

impl OwnedChild {
    fn signal(&self, signal: i32) {
        if self.anchored {
            unsafe {
                libc::kill(-(self.child.id() as i32), signal);
                // Also reach the direct child if it moved out of its group.
                libc::kill(self.child.id() as i32, signal);
            }
        }
    }

    fn exited(&mut self) -> io::Result<bool> {
        let mut info = unsafe { std::mem::zeroed::<libc::siginfo_t>() };
        let result = unsafe {
            libc::waitid(
                libc::P_PID,
                self.child.id(),
                &mut info,
                libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
            )
        };
        if result == 0 {
            return Ok(unsafe { info.si_pid() } != 0);
        }
        let error = io::Error::last_os_error();
        if error.raw_os_error() == Some(libc::ECHILD) {
            self.anchored = false;
        }
        Err(error)
    }

    fn reap(&mut self, outcome: &mut Outcome) {
        match self.child.try_wait() {
            Ok(Some(status)) => {
                self.anchored = false;
                outcome.child_reaped = true;
                outcome.exit_code = status.code();
                // Observation only, never a destructive signal after reaping.
                outcome.local_group_absent =
                    unsafe { libc::kill(-(self.child.id() as i32), 0) < 0 }
                        && io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH);
            }
            Err(error) if error.raw_os_error() == Some(libc::ECHILD) => {
                self.anchored = false;
            }
            _ => {}
        }
    }
}

impl Drop for OwnedChild {
    fn drop(&mut self) {
        if !self.anchored {
            return;
        }
        // Panic/early-return backstop. Never an unbounded Child::wait().
        if self.exited().is_err() && !self.anchored {
            return;
        }
        self.signal(libc::SIGKILL);
        let until = Instant::now() + FINAL_WAIT;
        loop {
            match self.child.try_wait() {
                Ok(Some(_)) => break,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(_) => break,
                Ok(None) => {}
            }
            if Instant::now() >= until {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

fn valid(request: &Request) -> bool {
    request.executable.is_absolute()
        && !request.arguments.is_empty()
        && request.arguments.len() <= 16
        && request
            .arguments
            .iter()
            .all(|arg| !arg.as_encoded_bytes().contains(&0))
        && request.arguments.iter().fold(0usize, |total, arg| {
            total.saturating_add(arg.as_encoded_bytes().len())
        }) <= 65536
        && request.job_context.as_ref().is_none_or(|context| {
            let bytes = context.as_encoded_bytes();
            bytes.len() <= 4096 && !bytes.contains(&0)
        })
        && request.cwd.is_absolute()
        && request.prompt.len() <= 64 * 1024
        && (Duration::from_secs(1)..=Duration::from_secs(3600)).contains(&request.timeout)
        && (1024..=16 * 1024 * 1024).contains(&request.max_output_bytes)
}

fn nonblocking(fd: i32) -> io::Result<()> {
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags < 0 || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

fn retain(outcome: &mut Outcome, index: usize, bytes: &[u8], limit: usize) -> bool {
    let available = limit.saturating_sub(outcome.stdout.len() + outcome.stderr.len());
    let target = if index == 0 {
        &mut outcome.stdout
    } else {
        &mut outcome.stderr
    };
    target.extend_from_slice(&bytes[..bytes.len().min(available)]);
    if bytes.len() > available {
        outcome.output_complete = false;
        return false;
    }
    true
}

fn require_prompt_delivery(outcome: &mut Outcome, written: usize, expected: usize) {
    if written != expected {
        outcome.status = Status::CaptureError;
        outcome.output_complete = false;
    }
}

fn stop_cause(current: Status, cancelled: bool, expired: bool) -> Option<Status> {
    if !matches!(current, Status::Exited) {
        Some(current)
    } else if cancelled {
        Some(Status::Cancelled)
    } else if expired {
        Some(Status::Timeout)
    } else {
        None
    }
}

fn runtime_cancel_requested(stopping: bool, runtime: &mut dyn FnMut(bool) -> bool) -> bool {
    runtime(stopping) && !stopping
}

fn poll_runtime(
    lease: &SignalLease,
    runtime: &mut dyn FnMut(bool) -> bool,
    current: Status,
    deadline: Instant,
) -> Option<Status> {
    let cause = stop_cause(current, lease.cancelled(), Instant::now() >= deadline);
    // Poll even during cleanup so the owner can refuse late control requests.
    if runtime_cancel_requested(cause.is_some(), runtime) {
        lease.request_cancel();
    }
    stop_cause(
        cause.unwrap_or(Status::Exited),
        lease.cancelled(),
        Instant::now() >= deadline,
    )
}

/// Inherits provider configuration/credentials. The app holds the actual lease
/// from before owner readiness through final persistence; this call never resets it.
pub(crate) fn run(
    request: &Request,
    lease: &SignalLease,
    runtime: &mut dyn FnMut(bool) -> bool,
) -> Outcome {
    run_with_progress(request, lease, &mut |_| {}, runtime)
}

/// Both callbacks are synchronous and must be nonblocking and nonpanicking.
/// Runtime receives actual stopping state; true requests cancellation only while
/// active. The lease holder must not start another transport with the same lease.
/// Elapsed time includes setup and cleanup, not necessarily active provider work.
/// Observers receive no captured output and cannot report transport failures.
pub(crate) fn run_with_progress(
    request: &Request,
    lease: &SignalLease,
    observer: &mut dyn FnMut(TransportProgress),
    runtime: &mut dyn FnMut(bool) -> bool,
) -> Outcome {
    let started = Instant::now();
    let mut progress = RateLimiter::new();
    let mut outcome = Outcome {
        status: Status::SpawnError,
        exit_code: None,
        stdout: Vec::new(),
        stderr: Vec::new(),
        output_complete: false,
        child_reaped: false,
        local_group_absent: false,
    };
    if !valid(request) {
        return outcome;
    }
    let deadline = started + request.timeout;
    let Ok(bound) = crate::platform::job_descriptor_bound() else {
        return outcome;
    };
    if let Some(cause) = poll_runtime(lease, runtime, Status::Exited, deadline) {
        outcome.status = cause;
        return outcome;
    }
    let mut command = Command::new(&request.executable);
    command
        .args(&request.arguments)
        .current_dir(&request.cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    command.env_remove(JOB_CONTEXT_ENV);
    if let Some(context) = &request.job_context {
        command.env(JOB_CONTEXT_ENV, context);
    }
    unsafe {
        command.pre_exec(move || {
            if libc::setsid() < 0 {
                return Err(io::Error::last_os_error());
            }
            crate::platform::job_child_cloexec(bound)
        });
    }
    if let Some(cause) = poll_runtime(lease, runtime, Status::Exited, deadline) {
        outcome.status = cause;
        return outcome;
    }
    let Ok(child) = command.spawn() else {
        return outcome;
    };
    let mut owned = OwnedChild {
        child,
        anchored: true,
    };
    observer(TransportProgress::Started);
    let mut stdin = owned.child.stdin.take();
    let mut stdout = owned.child.stdout.take().map(OwnedFd::from).map(File::from);
    let mut stderr = owned.child.stderr.take().map(OwnedFd::from).map(File::from);
    let fds = [
        stdin.as_ref().map(AsRawFd::as_raw_fd),
        stdout.as_ref().map(AsRawFd::as_raw_fd),
        stderr.as_ref().map(AsRawFd::as_raw_fd),
    ];
    let ready = fds
        .iter()
        .all(|fd| fd.is_some_and(|fd| nonblocking(fd).is_ok()));
    outcome.status = if ready {
        Status::Exited
    } else {
        Status::CaptureError
    };
    outcome.output_complete = ready;
    let mut stopping = if ready { None } else { Some(Instant::now()) };
    if !ready {
        // A failed O_NONBLOCK setup must not leave a blocking pipe in the loop.
        stdin.take();
        stdout.take();
        stderr.take();
        owned.signal(libc::SIGTERM);
    }
    let mut killed_at = None;
    let mut written = 0;
    loop {
        let reason = poll_runtime(lease, runtime, outcome.status, deadline);
        let now = Instant::now();
        if let Some(reason) = reason.filter(|_| stopping.is_none()) {
            outcome.status = reason;
            stopping = Some(now);
            if killed_at.is_none() {
                owned.signal(if matches!(reason, Status::Cancelled) {
                    libc::SIGINT
                } else {
                    libc::SIGTERM
                });
            }
        }
        // WNOWAIT preserves the group anchor until the last destructive signal.
        if owned.anchored && killed_at.is_none() {
            match owned.exited() {
                Ok(true) if stopping.is_none() => {
                    require_prompt_delivery(&mut outcome, written, request.prompt.len());
                    owned.signal(libc::SIGKILL);
                    killed_at = Some(now);
                }
                Ok(_) => {}
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(_) => {
                    outcome.output_complete = false;
                    if stopping.is_none() {
                        outcome.status = Status::CaptureError;
                        stopping = Some(now);
                        owned.signal(libc::SIGTERM);
                    }
                }
            }
        }
        if killed_at.is_none() && stopping.is_some_and(|at| now.duration_since(at) >= GRACE) {
            owned.signal(libc::SIGKILL);
            killed_at = Some(now);
        }
        if killed_at.is_some() && owned.anchored {
            owned.reap(&mut outcome);
        }
        if stopping.is_some() || killed_at.is_some() || written == request.prompt.len() {
            stdin.take();
        }
        if outcome.child_reaped && stdout.is_none() && stderr.is_none() {
            // Last active-control boundary: exit zero is a physical fact, not
            // permission to ignore a cancellation accepted before finalization.
            if let Some(cause) = poll_runtime(lease, runtime, outcome.status, deadline) {
                outcome.status = cause;
            }
            break;
        }
        if killed_at.is_some_and(|at| now.duration_since(at) >= FINAL_WAIT) {
            outcome.output_complete &= stdout.is_none() && stderr.is_none();
            break;
        }
        let elapsed = started.elapsed();
        if progress.due(elapsed) {
            observer(TransportProgress::Elapsed(elapsed));
        }
        let mut polls = [
            libc::pollfd {
                fd: stdin.as_ref().map_or(-1, AsRawFd::as_raw_fd),
                events: libc::POLLOUT,
                revents: 0,
            },
            libc::pollfd {
                fd: stdout.as_ref().map_or(-1, AsRawFd::as_raw_fd),
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: stderr.as_ref().map_or(-1, AsRawFd::as_raw_fd),
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        // One bounded operation per descriptor per iteration: neither a full
        // stdin pipe nor a continuous stdout producer can starve stderr/time.
        let polled = unsafe { libc::poll(polls.as_mut_ptr(), polls.len() as libc::nfds_t, 20) };
        let mut failed =
            polled < 0 && io::Error::last_os_error().kind() != io::ErrorKind::Interrupted;
        if polls[0].revents != 0 {
            if let Some(pipe) = stdin.as_mut() {
                let end = request.prompt.len().min(written + 8192);
                match pipe.write(&request.prompt[written..end]) {
                    Ok(0) => {
                        failed = true;
                        stdin.take();
                    }
                    Ok(count) => written += count,
                    Err(error)
                        if matches!(
                            error.kind(),
                            io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock
                        ) => {}
                    Err(_) => {
                        failed = true;
                        stdin.take();
                    }
                }
            }
        }
        for (index, pipe) in [&mut stdout, &mut stderr].into_iter().enumerate() {
            if polls[index + 1].revents == 0 {
                continue;
            }
            let Some(reader) = pipe.as_mut() else {
                continue;
            };
            let mut buffer = [0; 8192];
            match reader.read(&mut buffer) {
                Ok(0) => {
                    pipe.take();
                }
                Ok(count) => {
                    if !retain(
                        &mut outcome,
                        index,
                        &buffer[..count],
                        request.max_output_bytes,
                    ) && stopping.is_none()
                    {
                        outcome.status = Status::OutputLimit;
                        stopping = Some(Instant::now());
                        owned.signal(libc::SIGTERM);
                    }
                }
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock
                    ) => {}
                Err(_) => {
                    failed = true;
                    pipe.take();
                }
            }
        }
        if failed {
            outcome.output_complete = false;
            if stopping.is_none() {
                outcome.status = Status::CaptureError;
                stopping = Some(Instant::now());
                owned.signal(libc::SIGTERM);
            }
        }
    }
    if !outcome.child_reaped {
        outcome.output_complete = false;
        if matches!(outcome.status, Status::Exited) {
            outcome.status = Status::CaptureError;
        }
    }
    outcome
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cancellation_latch_keeps_the_first_request_or_signal() {
        let latch = AtomicI32::new(0);
        latch_cancel(&latch, libc::SIGINT);
        latch_cancel(&latch, libc::SIGTERM);
        assert_eq!(latch.load(Ordering::Relaxed), libc::SIGINT);
        let latch = AtomicI32::new(0);
        latch_cancel(&latch, libc::SIGTERM);
        latch_cancel(&latch, libc::SIGINT);
        assert_eq!(latch.load(Ordering::Relaxed), libc::SIGTERM);
    }

    #[test]
    fn runtime_sees_stopping_and_cannot_replace_an_existing_cause() {
        for current in [
            Status::Timeout,
            Status::Cancelled,
            Status::CaptureError,
            Status::OutputLimit,
        ] {
            let cause = stop_cause(current, true, true).unwrap();
            assert_eq!(
                std::mem::discriminant(&cause),
                std::mem::discriminant(&current)
            );
        }
        let expired = stop_cause(Status::Exited, false, true).unwrap();
        assert!(matches!(expired, Status::Timeout));
        let mut seen = None;
        assert!(!runtime_cancel_requested(true, &mut |stopping| {
            seen = Some(stopping);
            true
        }));
        assert_eq!(seen, Some(true));
        assert!(runtime_cancel_requested(false, &mut |stopping| {
            assert!(!stopping);
            true
        }));
        assert!(matches!(
            stop_cause(expired, true, true),
            Some(Status::Timeout)
        ));
    }

    #[test]
    fn final_active_cancellation_overrides_success_not_physical_exit_facts() {
        let mut outcome = Outcome {
            status: Status::Exited,
            exit_code: Some(0),
            stdout: b"answer".to_vec(),
            stderr: b"diagnostic".to_vec(),
            output_complete: true,
            child_reaped: true,
            local_group_absent: true,
        };
        assert!(stop_cause(outcome.status, false, false).is_none());
        outcome.status = stop_cause(outcome.status, true, false).unwrap();
        assert!(matches!(outcome.status, Status::Cancelled));
        assert_eq!(outcome.exit_code, Some(0));
        assert!(outcome.child_reaped && outcome.local_group_absent && outcome.output_complete);
        assert_eq!(outcome.stdout, b"answer");
        assert_eq!(outcome.stderr, b"diagnostic");
    }

    #[test]
    fn progress_waits_for_five_seconds() {
        let mut limiter = RateLimiter::new();
        assert!(!limiter.due(Duration::ZERO));
        assert!(!limiter.due(Duration::from_millis(4900)));
        assert!(limiter.due(Duration::from_secs(5)));
        assert!(!limiter.due(Duration::from_secs(5)));
        assert!(!limiter.due(Duration::from_millis(9999)));
        assert!(limiter.due(Duration::from_secs(10)));
    }

    #[test]
    fn progress_skips_missed_ticks_without_catchup() {
        let mut limiter = RateLimiter::new();
        assert!(limiter.due(Duration::from_secs(23)));
        assert!(!limiter.due(Duration::from_secs(23)));
        assert!(!limiter.due(Duration::from_millis(27999)));
        assert!(limiter.due(Duration::from_secs(28)));
    }

    #[test]
    fn normal_exit_requires_complete_prompt_delivery() {
        for (written, expected) in [
            (0, 0),
            (8192, 8192),
            (65536, 65536),
            (0, 8192),
            (8192, 65536),
            (65535, 65536),
        ] {
            let mut outcome = Outcome {
                status: Status::Exited,
                exit_code: Some(0),
                stdout: b"valid answer".to_vec(),
                stderr: b"diagnostic".to_vec(),
                output_complete: true,
                child_reaped: true,
                local_group_absent: true,
            };
            require_prompt_delivery(&mut outcome, written, expected);
            assert_eq!(
                matches!(outcome.status, Status::Exited),
                written == expected
            );
            assert_eq!(
                matches!(outcome.status, Status::CaptureError),
                written != expected
            );
            assert_eq!(outcome.output_complete, written == expected);
            assert_eq!(outcome.exit_code, Some(0));
            assert_eq!(outcome.stdout, b"valid answer");
            assert_eq!(outcome.stderr, b"diagnostic");
        }
    }

    #[test]
    fn independently_enforces_request_limits() {
        let mut request = Request {
            executable: "/inert/fixture".into(),
            arguments: vec!["run".into()],
            job_context: None,
            cwd: "/".into(),
            prompt: vec![0; 65536],
            timeout: Duration::from_secs(1),
            max_output_bytes: 1024,
        };
        assert!(valid(&request));
        request.prompt.push(0);
        assert!(!valid(&request));
        request.prompt.clear();
        request.timeout = Duration::from_millis(999);
        assert!(!valid(&request));
        request.timeout = Duration::from_secs(3600);
        request.max_output_bytes = 16 * 1024 * 1024;
        assert!(valid(&request));
        request.arguments.clear();
        assert!(!valid(&request));
        request.arguments = vec!["run".into(); 17];
        assert!(!valid(&request));
        request.arguments = vec!["x".repeat(65536).into()];
        assert!(valid(&request));
        request.arguments.push("x".into());
        assert!(!valid(&request));
        request.arguments = vec!["run\0".into()];
        assert!(!valid(&request));
        request.arguments = vec!["run".into()];
        request.job_context = Some("x".repeat(4096).into());
        assert!(valid(&request));
        request.job_context = Some("x".repeat(4097).into());
        assert!(!valid(&request));
        request.job_context = Some("context\0".into());
        assert!(!valid(&request));
        request.job_context = None;
        assert!(valid(&request));
        request.executable = "fixture".into();
        assert!(!valid(&request));
    }

    #[test]
    fn binary_prefix_budget_is_shared() {
        let mut outcome = Outcome {
            status: Status::Exited,
            exit_code: None,
            stdout: vec![],
            stderr: vec![],
            output_complete: true,
            child_reaped: false,
            local_group_absent: false,
        };
        assert!(retain(&mut outcome, 0, &[0, 255], 3));
        assert!(!retain(&mut outcome, 1, &[128, 129], 3));
        assert_eq!(outcome.stdout, [0, 255]);
        assert_eq!(outcome.stderr, [128]);
        assert!(!outcome.output_complete);
    }
}
