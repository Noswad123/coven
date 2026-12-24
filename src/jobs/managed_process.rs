//! Fixed one/two-slot CLI supervision, not a provider runner or scheduler.
//! Only direct-child and original local-group facts are observed. A CLI/backend
//! can create another session; neither its quiescence nor remote cancellation is
//! proved here. The caller supplies the current Coven executable and closed argv.
use crate::job_process::{SignalLease, acquire_signal_lease};
use std::{
    ffi::OsString,
    fs::File,
    io::{self, Read},
    os::{
        fd::{AsRawFd, OwnedFd},
        unix::process::CommandExt,
    },
    path::PathBuf,
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

const STDOUT_LIMIT: usize = 1024 * 1024;
const STDERR_LIMIT: usize = 64 * 1024;
pub(super) const GIT_PROBE_BYTES: usize = 16 * 1024 * 1024;
pub(super) const IGNORE_QUERIES: usize = 256;
const CONTEXT_ENV: &str = "COVEN_JOB_CONTEXT";
const TICK: Duration = Duration::from_secs(5);
const CLEANUP: Duration = Duration::from_secs(7);
const DRAIN: Duration = Duration::from_secs(1);

pub(super) struct Invocation {
    pub executable: PathBuf,
    pub arguments: Vec<OsString>,
    pub cwd: PathBuf,
    pub job_context: Option<OsString>,
}

/// Closed public Ygg CLI only. No stdin/API protocol or intent overrides on apply.
pub(super) enum YggCall<'a> {
    Capabilities,
    Preview {
        source: &'a std::path::Path,
        base: &'a str,
        branch: &'a str,
        target: &'a std::path::Path,
        operation: &'a str,
    },
    Apply {
        source: &'a std::path::Path,
        plan: &'a std::path::Path,
        operation: &'a str,
    },
    Open {
        source: &'a std::path::Path,
        checkout: &'a str,
    },
}
impl YggCall<'_> {
    fn arguments(&self) -> Vec<OsString> {
        match self {
            Self::Capabilities => vec!["capabilities".into(), "--json".into()],
            Self::Preview {
                source,
                base,
                branch,
                target,
                operation,
            } => vec![
                "-C".into(),
                source.as_os_str().into(),
                "worktree".into(),
                "create".into(),
                "--branch-mode=new".into(),
                format!("--base={base}").into(),
                format!("--branch={branch}").into(),
                "--path".into(),
                target.as_os_str().into(),
                "--operation-id".into(),
                (*operation).into(),
                "--json".into(),
            ],
            Self::Apply {
                source,
                plan,
                operation,
            } => vec![
                "-C".into(),
                source.as_os_str().into(),
                "worktree".into(),
                "create".into(),
                "--plan-file".into(),
                plan.as_os_str().into(),
                "--operation-id".into(),
                (*operation).into(),
                "--apply".into(),
                "--json".into(),
            ],
            Self::Open { source, checkout } => vec![
                "-C".into(),
                source.as_os_str().into(),
                "worktree".into(),
                "open".into(),
                "--checkout-id".into(),
                (*checkout).into(),
                "--json".into(),
            ],
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CallPolicy {
    Cli,
    Git,
    YggRead,
    YggApply,
}
impl CallPolicy {
    fn timeout(self) -> Option<Duration> {
        match self {
            Self::Cli => None,
            Self::Git => Some(Duration::from_secs(5)),
            Self::YggRead => Some(Duration::from_secs(10)),
            Self::YggApply => Some(Duration::from_secs(120)),
        }
    }
}

/// Closed, read-only Git vocabulary. No caller-provided revision or pathspec.
#[derive(Clone, Copy)]
pub(super) enum GitProbe {
    TopLevel,
    GitDirectory,
    CommonDirectory,
    Head,
    Status,
    Index,
    Sparse,
    Filters,
    StagedPatch,
    UnstagedPatch,
    StagedRaw,
    UnstagedRaw,
    Untracked,
    Branch,
}

impl GitProbe {
    fn arguments(self) -> Vec<OsString> {
        let command: &[&str] = match self {
            Self::TopLevel => &["rev-parse", "--show-toplevel"],
            Self::GitDirectory => &["rev-parse", "--absolute-git-dir"],
            Self::CommonDirectory => &["rev-parse", "--path-format=absolute", "--git-common-dir"],
            Self::Head => &["rev-parse", "--verify", "HEAD^{commit}"],
            Self::Status => &[
                "status",
                "--porcelain=v1",
                "-z",
                "--untracked-files=all",
                "--ignore-submodules=none",
            ],
            Self::Index => &["ls-files", "--sparse", "--stage", "-v", "-z"],
            Self::Sparse => &["config", "--bool", "--get", "core.sparseCheckout"],
            Self::Filters => &["config", "--null", "--get-regexp", "^filter\\."],
            Self::StagedPatch => &[
                "diff",
                "--cached",
                "--no-ext-diff",
                "--no-textconv",
                "--no-renames",
                "--binary",
                "--full-index",
                "--no-color",
                "HEAD",
                "--",
            ],
            Self::UnstagedPatch => &[
                "diff",
                "--no-ext-diff",
                "--no-textconv",
                "--no-renames",
                "--binary",
                "--full-index",
                "--no-color",
                "--",
            ],
            Self::StagedRaw => &[
                "diff",
                "--cached",
                "--raw",
                "--no-abbrev",
                "--no-ext-diff",
                "--no-textconv",
                "--no-renames",
                "-z",
                "HEAD",
                "--",
            ],
            Self::UnstagedRaw => &[
                "diff",
                "--raw",
                "--no-abbrev",
                "--no-ext-diff",
                "--no-textconv",
                "--no-renames",
                "-z",
                "--",
            ],
            Self::Untracked => &["ls-files", "--others", "--exclude-standard", "-z"],
            Self::Branch => &["symbolic-ref", "--quiet", "HEAD"],
        };
        git_arguments(command)
    }
}

fn git_arguments(command: &[&str]) -> Vec<OsString> {
    [
        "--no-pager",
        "--no-optional-locks",
        "--no-lazy-fetch",
        "-c",
        "core.fsmonitor=false",
        "-c",
        "core.untrackedCache=false",
        "-c",
        "core.fileMode=true",
        "-c",
        "core.quotePath=true",
        "-c",
        "diff.ignoreSubmodules=none",
        "-c",
        "diff.relative=false",
        "-c",
        "diff.algorithm=myers",
        "-c",
        "diff.context=3",
    ]
    .into_iter()
    .chain(command.iter().copied())
    .map(OsString::from)
    .collect()
}

fn ignore_path(path: &std::path::Path) -> crate::Result<OsString> {
    let bytes = path.as_os_str().as_encoded_bytes();
    if bytes.is_empty()
        || bytes.contains(&0)
        || bytes
            .split(|byte| *byte == b'/')
            .any(|part| part.is_empty() || part == b"." || part == b"..")
    {
        return Err(crate::Error("job_review_path_unsafe"));
    }
    if bytes.len() > 4096 {
        return Err(crate::Error("job_review_tree_scan_limit"));
    }
    // Git distinguishes an existing directory from a synthetic trailing-slash path.
    Ok(path.as_os_str().to_owned())
}

fn ignored_status(code: Option<i32>, stdout: &[u8], stderr: &[u8]) -> crate::Result<bool> {
    if !stdout.is_empty() || !stderr.is_empty() {
        return Err(crate::Error("job_review_git_probe_failed"));
    }
    match code {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        _ => Err(crate::Error("job_review_git_probe_failed")),
    }
}

#[derive(Default)]
struct IgnoreBudget {
    queries: usize,
}

impl IgnoreBudget {
    fn charge(&mut self) -> crate::Result<()> {
        self.queries = self.queries.saturating_add(1);
        if self.queries > IGNORE_QUERIES {
            return Err(crate::Error("job_review_ignore_query_limit"));
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct GitBudgetUsage {
    pub(super) ignore_queries: usize,
    pub(super) probe_bytes: usize,
}

/// Status is one of exited/spawn_error/capture_error/output_limit/cancelled/
/// timed_out/not_started. `exited` does not imply a zero exit code or valid answer.
/// `forced` means SIGTERM/SIGKILL escalation was attempted on an unexited CLI;
/// the final group sweep after an observed CLI exit does not set it.
/// Consumers must project metadata explicitly, not log/serialize captured secrets.
#[derive(Debug, serde::Serialize)]
pub(super) struct InvocationResult {
    pub status: &'static str,
    pub started: bool,
    pub exit_code: Option<i32>,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub capture_complete: bool,
    pub child_reaped: bool,
    pub local_group_absent: bool,
    pub forced: bool,
}

impl InvocationResult {
    fn not_started() -> Self {
        Self {
            status: "not_started",
            started: false,
            exit_code: None,
            stdout: Vec::new(),
            stderr: Vec::new(),
            capture_complete: false,
            child_reaped: false,
            local_group_absent: false,
            forced: false,
        }
    }
}

pub(super) enum Event {
    Started(usize),
    Elapsed(Duration),
}

struct RateLimiter {
    next: Duration,
}

impl RateLimiter {
    fn due(&mut self, elapsed: Duration) -> bool {
        if elapsed < self.next {
            return false;
        }
        self.next = elapsed.saturating_add(TICK);
        true
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StopStage {
    Interrupt,
    Terminate,
    Kill,
    Expired,
}

fn stop_stage(elapsed: Duration) -> StopStage {
    if elapsed >= CLEANUP {
        StopStage::Expired
    } else if elapsed >= Duration::from_secs(6) {
        StopStage::Kill
    } else if elapsed >= Duration::from_secs(5) {
        StopStage::Terminate
    } else {
        StopStage::Interrupt
    }
}

fn valid_window(start: Instant, deadline: Instant, now: Instant) -> bool {
    start <= now
        && deadline > now
        && deadline
            .checked_duration_since(start)
            .is_some_and(|duration| duration <= Duration::from_secs(3600))
}

fn remaining(deadline: Instant, now: Instant) -> Option<u64> {
    deadline
        .checked_duration_since(now)
        .map(|duration| duration.as_secs())
        .filter(|seconds| *seconds >= 1)
}

fn root_stop_cause(
    current: Option<(&'static str, Instant)>,
    cancelled: bool,
    deadline: Instant,
    now: Instant,
) -> Option<(&'static str, Instant)> {
    current.or_else(|| {
        if cancelled {
            Some(("cancelled", now))
        } else if now >= deadline {
            Some(("timed_out", deadline))
        } else {
            None
        }
    })
}

fn valid(request: &Invocation) -> bool {
    request.executable.is_absolute()
        && !request
            .executable
            .as_os_str()
            .as_encoded_bytes()
            .contains(&0)
        && request.cwd.is_absolute()
        && !request.cwd.as_os_str().as_encoded_bytes().contains(&0)
        && !request.arguments.is_empty()
        && request.arguments.len() <= 32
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
}

fn nonblocking(fd: i32) -> io::Result<()> {
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags < 0 || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

fn retain(target: &mut Vec<u8>, bytes: &[u8], limit: usize) -> bool {
    let available = limit.saturating_sub(target.len());
    target.extend_from_slice(&bytes[..bytes.len().min(available)]);
    bytes.len() <= available
}

struct Slot {
    child: Option<Child>,
    anchored: bool,
    stdout: Option<File>,
    stderr: Option<File>,
    result: InvocationResult,
    stopped_at: Option<Instant>,
    term_sent: bool,
    kill_sent: bool,
    drain_until: Option<Instant>,
    done: bool,
}

impl Slot {
    fn new() -> Self {
        Self {
            child: None,
            anchored: false,
            stdout: None,
            stderr: None,
            result: InvocationResult::not_started(),
            stopped_at: None,
            term_sent: false,
            kill_sent: false,
            drain_until: None,
            done: true,
        }
    }

    fn register(&mut self, child: Child) {
        self.child = Some(child);
        self.anchored = true;
        self.done = false;
        self.result.started = true;
        self.result.status = "exited";
        self.result.capture_complete = true;
    }

    fn signal(&self, signal: i32, group: bool) {
        if !self.anchored {
            return;
        }
        if let Some(child) = &self.child {
            let pid = child.id() as i32;
            unsafe {
                if group {
                    libc::kill(-pid, signal);
                }
                libc::kill(pid, signal);
            }
        }
    }

    fn begin_stop(&mut self, status: &'static str, at: Instant) {
        if self.done || self.stopped_at.is_some() {
            return;
        }
        self.result.status = status;
        self.stopped_at = Some(at);
        // Signal the CLI first, not its backend's independent session. Its own
        // leaf supervisor gets five seconds to perform cooperative cleanup.
        self.signal(libc::SIGINT, false);
    }

    fn capture_failed(&mut self, status: &'static str, now: Instant) {
        self.result.capture_complete = false;
        self.begin_stop(status, now);
    }

    fn exited(&mut self) -> io::Result<bool> {
        let Some(child) = &self.child else {
            return Ok(false);
        };
        let mut info = unsafe { std::mem::zeroed::<libc::siginfo_t>() };
        if unsafe {
            libc::waitid(
                libc::P_PID,
                child.id(),
                &mut info,
                libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
            )
        } == 0
        {
            return Ok(unsafe { info.si_pid() } != 0);
        }
        let error = io::Error::last_os_error();
        if error.raw_os_error() == Some(libc::ECHILD) {
            self.anchored = false;
        }
        Err(error)
    }

    fn reap(&mut self) {
        if !self.anchored {
            return;
        }
        let Some(child) = self.child.as_mut() else {
            return;
        };
        match child.try_wait() {
            Ok(Some(status)) => {
                self.anchored = false;
                self.result.child_reaped = true;
                self.result.exit_code = status.code();
                // Observation only; never destructively signal a reaped identity.
                self.result.local_group_absent = unsafe { libc::kill(-(child.id() as i32), 0) < 0 }
                    && io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH);
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => {
                if error.raw_os_error() == Some(libc::ECHILD) {
                    self.anchored = false;
                }
                self.result.capture_complete = false;
                if self.result.status == "exited" {
                    self.result.status = "capture_error";
                }
            }
            Ok(None) => {}
        }
    }

    fn finish(&mut self) {
        self.result.capture_complete &=
            self.result.child_reaped && self.stdout.is_none() && self.stderr.is_none();
        if !self.result.capture_complete && self.result.status == "exited" {
            self.result.status = "capture_error";
        }
        self.stdout.take();
        self.stderr.take();
        self.done = true;
    }

    fn advance(&mut self, now: Instant) {
        if self.done {
            return;
        }
        if self.anchored && !self.kill_sent {
            match self.exited() {
                Ok(true) => {
                    // Last destructive group signal while the zombie still
                    // anchors the PGID. Do not wait for inherited pipes forever.
                    self.signal(libc::SIGKILL, true);
                    self.kill_sent = true;
                    self.drain_until = Some(now + DRAIN);
                }
                Ok(false) => {}
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(_) => {
                    self.capture_failed("capture_error", now);
                    if !self.anchored {
                        self.drain_until = Some(now + DRAIN);
                    }
                }
            }
        }
        if let Some(at) = self.stopped_at {
            let stage = stop_stage(now.saturating_duration_since(at));
            if self.anchored && !self.kill_sent {
                if stage != StopStage::Interrupt && !self.term_sent {
                    self.signal(libc::SIGTERM, true);
                    self.term_sent = true;
                    self.result.forced = true;
                }
                if matches!(stage, StopStage::Kill | StopStage::Expired) {
                    self.signal(libc::SIGKILL, true);
                    self.kill_sent = true;
                    self.result.forced = true;
                }
            }
        }
        if self.kill_sent {
            self.reap();
        }
        if (!self.anchored && self.stdout.is_none() && self.stderr.is_none())
            || self
                .stopped_at
                .is_some_and(|at| now.saturating_duration_since(at) >= CLEANUP)
            || self.drain_until.is_some_and(|until| now >= until)
        {
            self.finish();
        }
    }

    fn read_pipe(&mut self, stderr: bool, now: Instant) {
        let pipe = if stderr {
            &mut self.stderr
        } else {
            &mut self.stdout
        };
        let Some(reader) = pipe.as_mut() else { return };
        let mut buffer = [0; 8192];
        match reader.read(&mut buffer) {
            Ok(0) => {
                pipe.take();
            }
            Ok(count) => {
                let (target, limit) = if stderr {
                    (&mut self.result.stderr, STDERR_LIMIT)
                } else {
                    (&mut self.result.stdout, STDOUT_LIMIT)
                };
                if !retain(target, &buffer[..count], limit) {
                    self.capture_failed("output_limit", now);
                }
            }
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock
                ) => {}
            Err(_) => {
                pipe.take();
                self.capture_failed("capture_error", now);
            }
        }
    }
}

pub(super) struct Supervisor {
    lease: SignalLease,
    start: Instant,
    deadline: Instant,
    root_stop: Option<(&'static str, Instant)>,
    progress: RateLimiter,
    slots: Vec<Slot>,
    probe_bytes: usize,
    ignore_budget: IgnoreBudget,
    ygg_bytes: usize,
    ygg_calls: usize,
}

impl Supervisor {
    pub(super) fn git_budget_usage(&self) -> GitBudgetUsage {
        GitBudgetUsage {
            ignore_queries: self.ignore_budget.queries,
            probe_bytes: self.probe_bytes,
        }
    }

    pub(super) fn new(start: Instant, deadline: Instant) -> crate::Result<Self> {
        if !valid_window(start, deadline, Instant::now()) {
            return Err(crate::Error("managed_process_deadline_invalid"));
        }
        let lease = acquire_signal_lease()
            .ok_or(crate::Error("managed_process_signal_lease_unavailable"))?;
        Ok(Self {
            lease,
            start,
            deadline,
            root_stop: None,
            progress: RateLimiter { next: TICK },
            slots: Vec::new(),
            probe_bytes: 0,
            ignore_budget: IgnoreBudget::default(),
            ygg_bytes: 0,
            ygg_calls: 0,
        })
    }

    pub(super) fn stop_reason(&self) -> Option<&'static str> {
        root_stop_cause(
            self.root_stop,
            self.lease.cancelled(),
            self.deadline,
            Instant::now(),
        )
        .map(|(reason, _)| reason)
    }

    pub(super) fn remaining_seconds(&self) -> Option<u64> {
        if self.stop_reason().is_some() {
            return None;
        }
        remaining(self.deadline, Instant::now())
    }

    fn refresh_stop(&mut self, now: Instant) {
        self.root_stop =
            root_stop_cause(self.root_stop, self.lease.cancelled(), self.deadline, now);
        if let Some((reason, at)) = self.root_stop {
            for slot in &mut self.slots {
                slot.begin_stop(reason, at);
            }
        }
    }

    /// Poll between phases and before workflow gates/final persistence as well
    /// as in run_phase. True requests latch cancellation only while root-active;
    /// a late request cannot replace the first cause or renew its cleanup clock.
    pub(super) fn poll_control(&mut self, runtime: &mut dyn FnMut(bool) -> bool) {
        self.refresh_stop(Instant::now());
        let stopping = self.root_stop.is_some();
        if runtime(stopping) && !stopping {
            self.lease.request_cancel();
        }
        self.refresh_stop(Instant::now());
    }

    /// Both callbacks must not block or panic; nested library execution is
    /// refused by the shared lease. No event carries output/context/authority.
    /// All dispatches precede the first wait. Failures stay in their input slot.
    pub(super) fn run_phase(
        &mut self,
        requests: &[Invocation],
        observer: &mut dyn FnMut(Event),
        runtime: &mut dyn FnMut(bool) -> bool,
    ) -> Vec<InvocationResult> {
        self.run_phase_inner(requests, observer, runtime, CallPolicy::Cli)
    }

    pub(super) fn ygg_call(
        &mut self,
        executable: &std::path::Path,
        cwd: &std::path::Path,
        call: YggCall<'_>,
        runtime: &mut dyn FnMut(bool) -> bool,
    ) -> crate::Result<InvocationResult> {
        if self.ygg_calls >= 10 || self.ygg_bytes >= 8 * 1024 * 1024 {
            return Err(crate::Error("attempt_ygg_budget_exhausted"));
        }
        self.ygg_calls += 1;
        let policy = if matches!(call, YggCall::Apply { .. }) {
            CallPolicy::YggApply
        } else {
            CallPolicy::YggRead
        };
        let request = Invocation {
            executable: executable.into(),
            cwd: cwd.into(),
            arguments: call.arguments(),
            job_context: None,
        };
        let result = self
            .run_phase_inner(&[request], &mut |_| {}, runtime, policy)
            .pop()
            .expect("one Ygg slot");
        self.ygg_bytes = self
            .ygg_bytes
            .saturating_add(result.stdout.len() + result.stderr.len());
        if self.ygg_bytes > 8 * 1024 * 1024 {
            return Err(crate::Error("attempt_ygg_budget_exhausted"));
        }
        Ok(result)
    }

    pub(super) fn git_commit_type(
        &mut self,
        executable: &std::path::Path,
        cwd: &std::path::Path,
        commit: &str,
        runtime: &mut dyn FnMut(bool) -> bool,
    ) -> crate::Result<Vec<u8>> {
        if !matches!(commit.len(), 40 | 64) || !commit.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(crate::Error("attempt_plan_invalid"));
        }
        let result = self.run_git_probe(
            executable,
            cwd,
            git_arguments(&["cat-file", "-t", commit]),
            runtime,
        )?;
        if result.exit_code != Some(0) {
            return Err(crate::Error("attempt_plan_invalid"));
        }
        Ok(result.stdout)
    }

    pub(super) fn git_probe(
        &mut self,
        executable: &std::path::Path,
        cwd: &std::path::Path,
        probe: GitProbe,
        runtime: &mut dyn FnMut(bool) -> bool,
    ) -> crate::Result<Vec<u8>> {
        let result = self.run_git_probe(executable, cwd, probe.arguments(), runtime)?;
        if !(result.exit_code == Some(0)
            || matches!(probe, GitProbe::Sparse | GitProbe::Filters)
                && result.exit_code == Some(1)
                && result.stdout.is_empty())
        {
            return Err(crate::Error("job_review_git_probe_failed"));
        }
        Ok(result.stdout)
    }

    pub(super) fn git_ignored(
        &mut self,
        executable: &std::path::Path,
        cwd: &std::path::Path,
        relative_path: &std::path::Path,
        runtime: &mut dyn FnMut(bool) -> bool,
    ) -> crate::Result<bool> {
        self.poll_control(runtime);
        if self.stop_reason().is_some() {
            return Err(crate::Error("job_review_capture_stopped"));
        }
        let path = ignore_path(relative_path)?;
        self.ignore_budget.charge()?;
        self.probe_bytes = self
            .probe_bytes
            .saturating_add(path.as_encoded_bytes().len());
        let mut arguments = git_arguments(&["check-ignore", "--quiet", "--"]);
        arguments.push(path);
        let result = self.run_git_probe(executable, cwd, arguments, runtime)?;
        ignored_status(result.exit_code, &result.stdout, &result.stderr)
    }

    fn run_git_probe(
        &mut self,
        executable: &std::path::Path,
        cwd: &std::path::Path,
        arguments: Vec<OsString>,
        runtime: &mut dyn FnMut(bool) -> bool,
    ) -> crate::Result<InvocationResult> {
        if self.probe_bytes >= GIT_PROBE_BYTES {
            return Err(crate::Error("job_review_git_aggregate_limit"));
        }
        let request = Invocation {
            executable: executable.into(),
            cwd: cwd.into(),
            arguments,
            job_context: None,
        };
        let result = self
            .run_phase_inner(&[request], &mut |_| {}, runtime, CallPolicy::Git)
            .pop()
            .expect("one probe slot");
        self.probe_bytes = self
            .probe_bytes
            .saturating_add(result.stdout.len() + result.stderr.len());
        if self.probe_bytes > GIT_PROBE_BYTES {
            return Err(crate::Error("job_review_git_aggregate_limit"));
        }
        if result.status != "exited"
            || !result.capture_complete
            || !result.child_reaped
            || !result.local_group_absent
            || self.stop_reason().is_some()
        {
            return Err(crate::Error("job_review_git_probe_failed"));
        }
        Ok(result)
    }

    fn run_phase_inner(
        &mut self,
        requests: &[Invocation],
        observer: &mut dyn FnMut(Event),
        runtime: &mut dyn FnMut(bool) -> bool,
        policy: CallPolicy,
    ) -> Vec<InvocationResult> {
        let call_deadline = policy.timeout().map(|timeout| Instant::now() + timeout);
        self.poll_control(runtime);
        if self.slots.iter().any(|slot| !slot.done || slot.anchored) {
            // An unreaped child after bounded cleanup is not permission to
            // launch another phase or exceed the two-active-child limit.
            return requests
                .iter()
                .map(|_| InvocationResult::not_started())
                .collect();
        }
        if !(1..=2).contains(&requests.len()) {
            return requests
                .iter()
                .map(|_| {
                    let mut result = InvocationResult::not_started();
                    result.status = "spawn_error";
                    result
                })
                .collect();
        }
        self.slots = requests.iter().map(|_| Slot::new()).collect();
        for (index, request) in requests.iter().enumerate() {
            self.poll_control(runtime);
            if self.stop_reason().is_some() {
                break;
            }
            if !valid(request) {
                self.slots[index].result.status = "spawn_error";
                continue;
            }
            let bound = match crate::platform::job_descriptor_bound() {
                Ok(bound) => bound,
                Err(_) => {
                    self.slots[index].result.status = "spawn_error";
                    continue;
                }
            };
            let mut command = Command::new(&request.executable);
            command
                .args(&request.arguments)
                .current_dir(&request.cwd)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .env_remove(CONTEXT_ENV);
            if let Some(context) = &request.job_context {
                command.env(CONTEXT_ENV, context);
            }
            if policy != CallPolicy::Cli {
                for (key, _) in std::env::vars_os() {
                    if key.as_encoded_bytes().starts_with(b"GIT_") {
                        command.env_remove(key);
                    }
                }
            }
            if policy == CallPolicy::Git {
                command
                    .env("GIT_TERMINAL_PROMPT", "0")
                    .env("GIT_NO_REPLACE_OBJECTS", "1")
                    .env("GIT_NO_LAZY_FETCH", "1")
                    .env("GIT_OPTIONAL_LOCKS", "0")
                    .env("LC_ALL", "C");
            }
            unsafe {
                command.pre_exec(move || {
                    if libc::setsid() < 0 {
                        return Err(io::Error::last_os_error());
                    }
                    crate::platform::job_child_cloexec(bound)
                });
            }
            // Include descriptor/configuration setup in the original budget.
            self.poll_control(runtime);
            if self.stop_reason().is_some() {
                break;
            }
            let child = match command.spawn() {
                Ok(child) => child,
                Err(_) => {
                    self.slots[index].result.status = "spawn_error";
                    continue;
                }
            };
            let slot = &mut self.slots[index];
            slot.register(child);
            let child = slot.child.as_mut().expect("registered CLI child");
            slot.stdout = child.stdout.take().map(OwnedFd::from).map(File::from);
            slot.stderr = child.stderr.take().map(OwnedFd::from).map(File::from);
            let ready = [&slot.stdout, &slot.stderr].iter().all(|pipe| {
                pipe.as_ref()
                    .is_some_and(|pipe| nonblocking(pipe.as_raw_fd()).is_ok())
            });
            if !ready {
                slot.stdout.take();
                slot.stderr.take();
                slot.capture_failed("capture_error", Instant::now());
            }
            observer(Event::Started(index));
        }
        loop {
            self.poll_control(runtime);
            let now = Instant::now();
            if let Some(deadline) = call_deadline {
                for slot in &mut self.slots {
                    if now >= deadline {
                        slot.begin_stop("timed_out", now);
                    }
                    if policy == CallPolicy::Git
                        && slot.stopped_at.is_some()
                        && !slot.kill_sent
                        && !slot.done
                    {
                        // Git has no cooperating leaf supervisor to protect.
                        // Apply root stops and stream overflow without a leaf grace.
                        slot.signal(libc::SIGKILL, true);
                        slot.kill_sent = true;
                        slot.result.forced = true;
                        slot.drain_until = Some(now + DRAIN);
                    }
                }
            }
            for slot in &mut self.slots {
                slot.advance(now);
            }
            if self.slots.iter().all(|slot| slot.done) {
                // Completed role facts remain intact; an accepted last-boundary
                // cancellation still decides the root workflow's terminal state.
                self.poll_control(runtime);
                break;
            }
            let elapsed = self.start.elapsed();
            if self.progress.due(elapsed) {
                observer(Event::Elapsed(elapsed));
            }
            let mut polls: [libc::pollfd; 4] = std::array::from_fn(|_| libc::pollfd {
                fd: -1,
                events: libc::POLLIN,
                revents: 0,
            });
            for (index, slot) in self.slots.iter().enumerate() {
                if slot.done {
                    continue;
                }
                polls[index * 2].fd = slot.stdout.as_ref().map_or(-1, AsRawFd::as_raw_fd);
                polls[index * 2 + 1].fd = slot.stderr.as_ref().map_or(-1, AsRawFd::as_raw_fd);
            }
            let polled = unsafe { libc::poll(polls.as_mut_ptr(), polls.len() as libc::nfds_t, 20) };
            let now = Instant::now();
            if polled < 0 {
                if io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
                    for slot in &mut self.slots {
                        if !slot.done {
                            slot.stdout.take();
                            slot.stderr.take();
                            slot.capture_failed("capture_error", now);
                        }
                    }
                }
                continue;
            }
            // One bounded read per ready stream per turn, across both roles.
            for (index, slot) in self.slots.iter_mut().enumerate() {
                if polls[index * 2].revents != 0 {
                    slot.read_pipe(false, now);
                }
                if polls[index * 2 + 1].revents != 0 {
                    slot.read_pipe(true, now);
                }
            }
        }
        self.slots
            .iter_mut()
            .map(|slot| std::mem::replace(&mut slot.result, InvocationResult::not_started()))
            .collect()
    }

    /// Finish owned cleanup before the app destroys its control owner. Runtime
    /// must be nonblocking/nonpanicking and always receives true (stopping);
    /// its return value cannot change the cause or renew any cleanup allowance.
    /// The signal lease remains held until this Supervisor is actually dropped.
    pub(super) fn shutdown(&mut self, runtime: &mut dyn FnMut(bool) -> bool) {
        let now = Instant::now();
        self.refresh_stop(now);
        for slot in &mut self.slots {
            if !slot.done {
                slot.begin_stop("cancelled", now);
                slot.stdout.take();
                slot.stderr.take();
            }
        }
        // All roles progress through their existing stop clocks concurrently.
        // Never restart a seven-second allowance for an already-stopped child.
        loop {
            let _ = runtime(true);
            let now = Instant::now();
            for slot in &mut self.slots {
                if slot.done {
                    if slot.kill_sent {
                        slot.reap();
                    }
                } else {
                    slot.advance(now);
                }
            }
            if self.slots.iter().all(|slot| slot.done) {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

impl Drop for Supervisor {
    fn drop(&mut self) {
        self.shutdown(&mut |_| false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ygg_policies_do_not_change_git_or_cli_deadlines() {
        assert_eq!(CallPolicy::Cli.timeout(), None);
        assert_eq!(CallPolicy::Git.timeout(), Some(Duration::from_secs(5)));
        assert_eq!(CallPolicy::YggRead.timeout(), Some(Duration::from_secs(10)));
        assert_eq!(
            CallPolicy::YggApply.timeout(),
            Some(Duration::from_secs(120))
        );
        let args = YggCall::Apply {
            source: std::path::Path::new("/source"),
            plan: std::path::Path::new("/retained/ygg.plan.json"),
            operation: "12345678-1234-4234-8234-123456789abc",
        }
        .arguments();
        assert!(args.iter().any(|arg| arg == "--apply"));
        assert!(
            !args
                .iter()
                .any(|arg| arg == "--base" || arg == "--branch" || arg == "--path" || arg == "api")
        );
        let request = Invocation {
            executable: "/fixture/ygg".into(),
            cwd: "/invocation".into(),
            arguments: args,
            job_context: None,
        };
        assert!(valid(&request));
    }

    #[test]
    fn ignore_paths_are_single_normal_relative_arguments_with_bounded_bytes() {
        use std::path::Path;
        for path in [
            "",
            ".",
            "..",
            "/absolute",
            "a/../b",
            "a/./b",
            "a//b",
            "a/",
            "nul\0byte",
        ] {
            assert_eq!(
                ignore_path(Path::new(path)).unwrap_err().code(),
                "job_review_path_unsafe"
            );
        }
        for path in ["-leading-option", ":(glob)*", "a b/line\nbreak"] {
            assert_eq!(ignore_path(Path::new(path)).unwrap(), OsString::from(path));
            let mut arguments = git_arguments(&["check-ignore", "--quiet", "--"]);
            arguments.push(ignore_path(Path::new(path)).unwrap());
            let request = Invocation {
                executable: "/usr/bin/git".into(),
                cwd: "/workspace".into(),
                arguments,
                job_context: None,
            };
            assert!(valid(&request));
            let tail = &request.arguments[request.arguments.len() - 4..];
            assert_eq!(
                tail,
                &[
                    OsString::from("check-ignore"),
                    OsString::from("--quiet"),
                    OsString::from("--"),
                    OsString::from(path)
                ]
            );
        }
        let exact = "p".repeat(4096);
        assert_eq!(
            ignore_path(Path::new(&exact))
                .unwrap()
                .as_encoded_bytes()
                .len(),
            4096
        );
        assert_eq!(
            ignore_path(Path::new(&"p".repeat(4097)))
                .unwrap_err()
                .code(),
            "job_review_tree_scan_limit"
        );
    }

    #[test]
    fn directory_ignore_queries_preserve_the_actual_path_without_a_synthetic_slash() {
        // Git 2.56.1 experiment: visible/* excludes visible/ but not visible;
        // ignored/ still excludes the existing directory queried as ignored.
        // This unit checks argument construction, not Git's ignore semantics.
        for path in [
            "visible",
            "ignored",
            "nested/deeper",
            "space dir",
            "line\nbreak",
            "-leading",
        ] {
            let argument = ignore_path(std::path::Path::new(path)).unwrap();
            let mut arguments = git_arguments(&["check-ignore", "--quiet", "--"]);
            arguments.push(argument);
            assert_eq!(arguments.last(), Some(&OsString::from(path)));
            assert_eq!(arguments[arguments.len() - 2], OsString::from("--"));
        }
    }

    #[test]
    fn quiet_ignore_status_is_typed_and_never_accepts_output_or_other_exits() {
        assert!(ignored_status(Some(0), b"", b"").unwrap());
        assert!(!ignored_status(Some(1), b"", b"").unwrap());
        for (code, stdout, stderr) in [
            (Some(2), b"".as_slice(), b"".as_slice()),
            (None, b"", b""),
            (Some(0), b"unexpected", b""),
            (Some(1), b"", b"error"),
        ] {
            assert_eq!(
                ignored_status(code, stdout, stderr).unwrap_err().code(),
                "job_review_git_probe_failed"
            );
        }
    }

    #[test]
    fn ignore_query_budget_accumulates_across_stages_and_stays_exhausted() {
        let mut budget = IgnoreBudget::default();
        for _stage in 0..4 {
            for _query in 0..64 {
                budget.charge().unwrap();
            }
        }
        for _ in 0..2 {
            assert_eq!(
                budget.charge().unwrap_err().code(),
                "job_review_ignore_query_limit"
            );
        }
    }

    #[test]
    fn fixed_git_probes_fit_closed_invocation_and_disable_active_integrations() {
        for probe in [
            GitProbe::TopLevel,
            GitProbe::GitDirectory,
            GitProbe::CommonDirectory,
            GitProbe::Head,
            GitProbe::Status,
            GitProbe::Index,
            GitProbe::Sparse,
            GitProbe::Filters,
            GitProbe::StagedPatch,
            GitProbe::UnstagedPatch,
            GitProbe::StagedRaw,
            GitProbe::UnstagedRaw,
            GitProbe::Untracked,
        ] {
            let request = Invocation {
                executable: "/usr/bin/git".into(),
                arguments: probe.arguments(),
                cwd: "/workspace".into(),
                job_context: None,
            };
            assert!(valid(&request));
            for flag in [
                "--no-pager",
                "--no-optional-locks",
                "--no-lazy-fetch",
                "core.fsmonitor=false",
            ] {
                assert!(request.arguments.iter().any(|argument| argument == flag));
            }
            if matches!(
                probe,
                GitProbe::StagedPatch
                    | GitProbe::UnstagedPatch
                    | GitProbe::StagedRaw
                    | GitProbe::UnstagedRaw
            ) {
                assert!(request.arguments.iter().any(|arg| arg == "--no-ext-diff"));
                assert!(request.arguments.iter().any(|arg| arg == "--no-textconv"));
            }
        }
    }

    fn invocation() -> Invocation {
        Invocation {
            executable: "/inert/coven".into(),
            arguments: vec!["job".into(), "run".into()],
            cwd: "/".into(),
            job_context: None,
        }
    }

    #[test]
    fn root_stop_keeps_the_first_cause_and_original_cleanup_origin() {
        let start = Instant::now();
        let deadline = start + Duration::from_secs(10);
        let timeout = root_stop_cause(None, false, deadline, deadline);
        assert_eq!(timeout, Some(("timed_out", deadline)));
        assert_eq!(
            root_stop_cause(timeout, true, deadline, deadline + TICK),
            timeout
        );
        let accepted_at = start + DRAIN;
        let cancelled = root_stop_cause(None, true, deadline, accepted_at);
        assert_eq!(cancelled, Some(("cancelled", accepted_at)));
        assert_eq!(
            root_stop_cause(cancelled, true, deadline, deadline + TICK),
            cancelled
        );
    }

    #[test]
    fn last_boundary_root_cancel_preserves_completed_role_facts() {
        let now = Instant::now();
        let root = root_stop_cause(None, true, now + TICK, now).unwrap();
        assert_eq!(root.0, "cancelled");
        let mut slot = Slot::new();
        slot.result = InvocationResult {
            status: "exited",
            started: true,
            exit_code: Some(0),
            stdout: b"answer".to_vec(),
            stderr: b"diagnostic".to_vec(),
            capture_complete: true,
            child_reaped: true,
            local_group_absent: true,
            forced: false,
        };
        slot.begin_stop(root.0, root.1);
        assert_eq!(slot.result.status, "exited");
        assert_eq!(slot.result.exit_code, Some(0));
        assert!(
            slot.result.child_reaped
                && slot.result.capture_complete
                && slot.result.local_group_absent
        );
        assert_eq!(slot.result.stdout, b"answer");
        assert_eq!(slot.result.stderr, b"diagnostic");
        assert!(!slot.result.forced);
    }

    #[test]
    fn validates_closed_invocation_bounds() {
        let mut request = invocation();
        assert!(valid(&request));
        request.arguments = vec!["x".into(); 32];
        assert!(valid(&request));
        request.arguments.push("x".into());
        assert!(!valid(&request));
        request.arguments = vec!["x".repeat(65536).into()];
        assert!(valid(&request));
        request.arguments.push("x".into());
        assert!(!valid(&request));
        request.arguments = vec!["x\0".into()];
        assert!(!valid(&request));
        request.arguments.clear();
        assert!(!valid(&request));
        request = invocation();
        request.job_context = Some("x".repeat(4096).into());
        assert!(valid(&request));
        request.job_context = Some("x".repeat(4097).into());
        assert!(!valid(&request));
        request.job_context = Some("x\0".into());
        assert!(!valid(&request));
        request = invocation();
        request.executable = "coven".into();
        assert!(!valid(&request));
    }

    #[test]
    fn deadline_is_original_and_remaining_seconds_are_floored() {
        let start = Instant::now();
        let deadline = start + Duration::from_secs(10);
        assert!(valid_window(start, deadline, start));
        assert!(!valid_window(
            start,
            start + Duration::from_secs(3601),
            start
        ));
        assert!(!valid_window(start, deadline, deadline));
        assert!(!valid_window(start + DRAIN, deadline, start));
        assert_eq!(
            remaining(deadline, start + Duration::from_millis(8001)),
            Some(1)
        );
        assert_eq!(
            remaining(deadline, start + Duration::from_millis(9001)),
            None
        );
        assert_eq!(remaining(deadline, deadline + DRAIN), None);
    }

    #[test]
    fn progress_has_no_initial_tick_or_catchup_storm() {
        let mut rate = RateLimiter { next: TICK };
        assert!(!rate.due(Duration::ZERO));
        assert!(!rate.due(Duration::from_millis(4900)));
        assert!(rate.due(TICK));
        assert!(!rate.due(TICK));
        assert!(rate.due(Duration::from_secs(23)));
        assert!(!rate.due(Duration::from_secs(23)));
        assert!(!rate.due(Duration::from_millis(27999)));
        assert!(rate.due(Duration::from_secs(28)));
    }

    #[test]
    fn stream_caps_preserve_separate_binary_prefixes() {
        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        assert!(retain(&mut stdout, &[0, 255], 3));
        assert!(retain(&mut stderr, &[128, 129], 2));
        assert!(!retain(&mut stdout, &[1, 2], 3));
        assert!(!retain(&mut stderr, &[130], 2));
        assert_eq!(stdout, [0, 255, 1]);
        assert_eq!(stderr, [128, 129]);
        assert_eq!(STDOUT_LIMIT, 1024 * 1024);
        assert_eq!(STDERR_LIMIT, 64 * 1024);
    }

    #[test]
    fn cleanup_escalation_has_one_seven_second_clock() {
        assert_eq!(stop_stage(Duration::ZERO), StopStage::Interrupt);
        assert_eq!(
            stop_stage(Duration::from_millis(4999)),
            StopStage::Interrupt
        );
        assert_eq!(stop_stage(Duration::from_secs(5)), StopStage::Terminate);
        assert_eq!(stop_stage(Duration::from_secs(6)), StopStage::Kill);
        assert_eq!(stop_stage(CLEANUP), StopStage::Expired);
        assert_eq!(stop_stage(CLEANUP + DRAIN), StopStage::Expired);
    }

    #[test]
    fn first_stop_reason_and_cleanup_clock_are_not_renewed() {
        let at = Instant::now();
        // No child/anchor: exercise transitions without process or signal I/O.
        let mut slot = Slot::new();
        slot.done = false;
        slot.begin_stop("output_limit", at);
        slot.begin_stop("timed_out", at + TICK);
        assert_eq!(slot.stopped_at, Some(at));
        assert_eq!(slot.result.status, "output_limit");
        slot.advance(at + CLEANUP);
        assert!(slot.done);
        assert!(!slot.result.capture_complete && !slot.result.child_reaped);
        assert!(!slot.result.forced);
    }

    #[test]
    fn unstarted_result_does_not_invent_cleanup_facts() {
        let result = InvocationResult::not_started();
        assert_eq!(result.status, "not_started");
        assert!(!result.started && !result.capture_complete && !result.child_reaped);
        assert!(!result.local_group_absent && !result.forced);
        assert_eq!(result.exit_code, None);
        assert!(result.stdout.is_empty() && result.stderr.is_empty());
    }
}
