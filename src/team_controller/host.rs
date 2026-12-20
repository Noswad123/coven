//! Actual owned Child and private IPC. No detached process, PID adoption, public
//! bootstrap command, or recovered start permit. Native orchestration is separate.
use super::publication::OwnershipLogIo;
use super::{
    budget::{ControlUnit, SharedStop},
    journal::{Journal, StartPermit},
    types::*,
    *,
};
use serde::Deserialize;
#[cfg(test)]
use std::os::{fd::FromRawFd, unix::process::CommandExt};
use std::{
    fs::File,
    io::{Read, Write},
    os::{
        fd::AsRawFd,
        unix::{fs::MetadataExt, net::UnixStream},
    },
    process::{Child, Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

const CHILD_FD: i32 = 198;
const START_BINDING_LIMIT: usize = 8192;
fn absent_flag(value: &bool) -> bool {
    !*value
}
pub(super) const DISPATCH_BATCH_FD: i32 = 193;
#[cfg(test)]
const HOST_EXECUTABLE_FD: i32 = 199;
#[cfg(test)]
const DIRECTORY_FDS: [i32; 2] = [190, 191]; // Outside worker targets 194..198.

#[cfg(test)]
fn duplicate_resource(file: &impl AsRawFd) -> Result<File> {
    let fd = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 240) };
    require(fd >= 0, "team_controller_resource_fd")?;
    // SAFETY: fcntl returned a NEW descriptor owned by this invocation.
    Ok(unsafe { File::from_raw_fd(fd) })
}
#[cfg(test)]
pub(crate) fn protect_resource_fds() -> Result<()> {
    if std::env::var_os("COVEN_T_DISPATCH_BATCH_FD").is_some() {
        require(
            std::env::var_os("COVEN_T_DISPATCH_BATCH_FD").as_deref()
                == Some(std::ffi::OsStr::new("1")),
            "dispatcher_batch_transport",
        )?;
        let flags = unsafe { libc::fcntl(DISPATCH_BATCH_FD, libc::F_GETFD) };
        require(
            flags >= 0
                && unsafe {
                    libc::fcntl(DISPATCH_BATCH_FD, libc::F_SETFD, flags | libc::FD_CLOEXEC)
                } >= 0,
            "dispatcher_batch_transport",
        )?;
    }
    if std::env::var_os("COVEN_T_FINALIZATION_FD").is_some() {
        require(
            std::env::var_os("COVEN_T_FINALIZATION_FD").as_deref()
                == Some(std::ffi::OsStr::new("1")),
            "dispatcher_finalization_transport",
        )?;
        let fd = super::resource_join::FINALIZATION_FD;
        let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
        require(
            flags >= 0 && unsafe { libc::fcntl(fd, libc::F_SETFD, flags | libc::FD_CLOEXEC) } >= 0,
            "dispatcher_finalization_transport",
        )?;
    }
    // The executable target is also protected before any worker exec, including
    // the legacy no-directory controlled Host.
    let executable_flags = unsafe { libc::fcntl(HOST_EXECUTABLE_FD, libc::F_GETFD) };
    if executable_flags >= 0 {
        require(
            unsafe {
                libc::fcntl(
                    HOST_EXECUTABLE_FD,
                    libc::F_SETFD,
                    executable_flags | libc::FD_CLOEXEC,
                )
            } >= 0,
            "team_controller_resource_fd",
        )?;
    }
    let claimed = std::env::var_os("COVEN_T_LIVE_K_DIRECTORY");
    if claimed.is_none() {
        return Ok(());
    }
    require(
        claimed.as_deref() == Some(std::ffi::OsStr::new("1")),
        "team_controller_directory_transport",
    )?;
    for fd in DIRECTORY_FDS.into_iter().chain([HOST_EXECUTABLE_FD]) {
        let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
        require(
            flags >= 0 && unsafe { libc::fcntl(fd, libc::F_SETFD, flags | libc::FD_CLOEXEC) } >= 0,
            "team_controller_directory_transport",
        )?;
    }
    Ok(())
}

#[cfg(test)]
struct ReceivedDirectorySlots(Option<[i32; 2]>);
#[cfg(test)]
struct PendingDirectorySlots([i32; 2]); // Borrowed until authenticated Owner/latch custody.
#[cfg(test)]
impl Drop for ReceivedDirectorySlots {
    fn drop(&mut self) {
        if let Some(slots) = self.0.take() {
            for fd in slots {
                unsafe {
                    libc::close(fd);
                }
            }
        }
    }
}
#[cfg(test)]
impl ReceivedDirectorySlots {
    fn validate_selection(
        &self,
        binding: &crate::coordination::native::DirectoryTransfer,
        scope: &(
            std::path::PathBuf,
            crate::native_delivery::wire::Workspace,
            String,
        ),
    ) -> Result<()> {
        let [a, b] = self.0.ok_or(crate::Error("selected_bootstrap_root"))?;
        let parent = duplicate_resource(&unsafe { std::os::fd::BorrowedFd::borrow_raw(a) })?;
        let journal = duplicate_resource(&unsafe { std::os::fd::BorrowedFd::borrow_raw(b) })?;
        binding.validate_bootstrap_files(&scope.0, &scope.1, &scope.2, &parent, &journal)
    }
    fn protect(&self) -> Result<()> {
        for fd in self
            .0
            .ok_or(crate::Error("team_controller_directory_transport_spent"))?
        {
            let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
            require(
                flags >= 0
                    && unsafe { libc::fcntl(fd, libc::F_SETFD, flags | libc::FD_CLOEXEC) } >= 0,
                "team_controller_directory_transport",
            )?;
        }
        Ok(())
    }
    fn into_files(mut self, _bootstrap: &OwnedHostContext) -> Result<(File, File)> {
        let [a, b] = self
            .0
            .take()
            .ok_or(crate::Error("team_controller_directory_transport"))?;
        // SAFETY: the original private bootstrap owns these slots exactly once;
        // File conversion additionally requires its sealed authenticated context.
        let parent = unsafe { File::from_raw_fd(a) };
        let journal = unsafe { File::from_raw_fd(b) };
        require(
            parent.metadata()?.is_dir() && journal.metadata()?.is_dir(),
            "team_controller_directory_transport",
        )?;
        Ok((parent, journal))
    }
}
#[cfg(test)]
fn receive_directory_files() -> Result<Option<PendingDirectorySlots>> {
    if std::env::var_os("COVEN_T_LIVE_K_DIRECTORY").is_none() {
        return Ok(None);
    }
    static TAKEN: AtomicBool = AtomicBool::new(false);
    require(
        !TAKEN.swap(true, Ordering::AcqRel),
        "team_controller_directory_transport_spent",
    )?;
    protect_resource_fds()?;
    Ok(Some(PendingDirectorySlots(DIRECTORY_FDS)))
}

pub(super) struct OperatorAction {
    pub checkpoint: [u8; 32],
    pub lineage: [u8; 32],
}
fn private_control(ipc: &UnixStream) -> Result<()> {
    // SAFETY: the live owned descriptor is not transferred by fcntl.
    let flags = unsafe { libc::fcntl(ipc.as_raw_fd(), libc::F_GETFD) };
    require(
        flags >= 0
            && unsafe { libc::fcntl(ipc.as_raw_fd(), libc::F_SETFD, flags | libc::FD_CLOEXEC) }
                >= 0,
        "team_controller_ipc",
    )
}

/// Owned private IPC monitor. It closes the execution gate before any cleanup
/// publication and is polled/joined in the concurrent owned-join allowance.
pub(super) struct StopMonitor {
    done: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
    action: Arc<Mutex<Option<OperatorAction>>>,
    advisory: UnixStream,
    gate: ExecutionGate,
}
impl StopMonitor {
    pub(super) fn consume_joined(self, gate: &ExecutionGate) -> Result<()> {
        require(
            self.gate.same(gate) && self.thread.is_none(),
            "dispatcher_monitor_not_joined",
        )?;
        self.request_stop();
        Ok(())
    }
    pub(super) fn take_action(&self) -> Result<Option<OperatorAction>> {
        self.action
            .lock()
            .map(|mut action| action.take())
            .map_err(|_| crate::Error("team_controller_ipc"))
    }
    pub(super) fn needs_operator(
        &mut self,
        checkpoint: &ExactRef,
        unit: &ControlUnit,
    ) -> Result<()> {
        send(
            &mut self.advisory,
            format!("needs-operator:{}\n", checkpoint.sha256).as_bytes(),
            unit,
        )
    }
    pub(super) fn request_stop(&self) {
        self.done.store(true, Ordering::Release);
    }
    pub(super) fn poll_joined(&mut self) -> bool {
        if self
            .thread
            .as_ref()
            .is_some_and(|thread| thread.is_finished())
        {
            let _ = self.thread.take().unwrap().join();
        }
        self.thread.is_none()
    }
    pub(super) fn start(
        mut ipc: UnixStream,
        gate: ExecutionGate,
        deadline: Instant,
    ) -> Result<Self> {
        private_control(&ipc)?;
        ipc.set_nonblocking(true)?;
        let advisory = ipc.try_clone()?;
        private_control(&advisory)?;
        let done = Arc::new(AtomicBool::new(false));
        let stop = done.clone();
        let action = Arc::new(Mutex::new(None));
        let commands = action.clone();
        let retained_gate = gate.clone();
        let thread = std::thread::Builder::new()
            .name("team-stop".into())
            .spawn(move || {
                let mut frame = [0; 73];
                let mut used = 0;
                let mut partial_since = None;
                let mut spent = false;
                while !stop.load(Ordering::Acquire) {
                    if Instant::now() >= deadline
                        || partial_since
                            .is_some_and(|at: Instant| at.elapsed() >= Duration::from_millis(200))
                    {
                        gate.close();
                        break;
                    }
                    match ipc.read(&mut frame[used..]) {
                        Ok(0) => {
                            gate.close();
                            break;
                        }
                        Ok(count) => {
                            partial_since.get_or_insert_with(Instant::now);
                            used += count;
                            if frame[0] != b'L' || spent {
                                gate.close();
                                break;
                            }
                            if used == frame.len() {
                                if u64::from_be_bytes(frame[1..9].try_into().unwrap()) != 1 {
                                    gate.close();
                                    break;
                                }
                                let Ok(mut latch) = commands.lock() else {
                                    gate.close();
                                    break;
                                };
                                *latch = Some(OperatorAction {
                                    checkpoint: frame[9..41].try_into().unwrap(),
                                    lineage: frame[41..73].try_into().unwrap(),
                                });
                                spent = true;
                                used = 0;
                                partial_since = None;
                            }
                        }
                        Err(e)
                            if e.kind() == std::io::ErrorKind::WouldBlock
                                || e.kind() == std::io::ErrorKind::Interrupted => {}
                        Err(_) => {
                            gate.close();
                            break;
                        }
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
            })?;
        Ok(Self {
            done,
            thread: Some(thread),
            action,
            advisory,
            gate: retained_gate,
        })
    }
}
impl Drop for StopMonitor {
    fn drop(&mut self) {
        self.request_stop();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

#[derive(Clone)]
pub(super) struct ExecutionGate {
    open: Arc<Mutex<bool>>,
    stop: SharedStop,
    dispatch: Arc<Mutex<usize>>,
    latch_attempted: Arc<AtomicBool>,
}
pub(super) struct DispatchLease(Arc<Mutex<usize>>);
impl Drop for DispatchLease {
    fn drop(&mut self) {
        *self.0.lock().unwrap_or_else(|e| e.into_inner()) -= 1;
    }
}
impl ExecutionGate {
    pub(super) fn closed(&self) -> bool {
        !*self.open.lock().unwrap_or_else(|e| e.into_inner()) && self.stop.is_closed()
    }
    pub(super) fn dispatch_quiescent(&self) -> bool {
        *self.dispatch.lock().unwrap_or_else(|e| e.into_inner()) == 0
    }
    pub(super) fn latch_attempted(&self) -> bool {
        self.latch_attempted.load(Ordering::Acquire)
    }
    pub(super) fn same(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.open, &other.open)
    }
    pub(super) fn new() -> Self {
        Self {
            open: Arc::new(Mutex::new(true)),
            stop: SharedStop::new(),
            dispatch: Arc::new(Mutex::new(0)),
            latch_attempted: Arc::new(AtomicBool::new(false)),
        }
    }
    pub(super) fn close(&self) {
        #[cfg(all(test, target_os = "linux"))]
        self.stop.fence_normal();
        let mut open = self.open.lock().unwrap_or_else(|e| e.into_inner());
        #[cfg(all(test, unix))]
        let closing = *open;
        *open = false;
        self.stop.close();
        #[cfg(all(test, unix))]
        let closed = if closing {
            super::measurement::now()
        } else {
            None
        };
        #[cfg(all(test, unix))]
        drop(open);
        #[cfg(all(test, unix))]
        super::measurement::point_at(
            super::measurement::Metric::GateClose,
            closed,
            super::measurement::Status::Ok,
        );
    }
    pub(super) fn lock_open(&self) -> Result<std::sync::MutexGuard<'_, bool>> {
        let open = self
            .open
            .lock()
            .map_err(|_| crate::Error("team_controller_owner_unavailable"))?;
        require(*open && !self.stop.is_closed(), "team_controller_stopped")?;
        Ok(open)
    }
    pub(super) fn stop_flag(&self) -> &SharedStop {
        &self.stop
    }
    /// Retain only across a pure admission tail, never I/O, callbacks or waits.
    #[cfg(all(test, target_os = "linux"))]
    pub(super) fn try_lock_open(&self) -> Result<std::sync::MutexGuard<'_, bool>> {
        self.stop.observe_normal_stop()?;
        let open = self.open.try_lock().map_err(|_| {
            self.stop.fence_normal();
            crate::Error("group_owner_gate_unavailable")
        })?;
        if !*open || self.stop.is_closed() {
            self.stop.fence_normal();
            return Err(crate::Error("team_controller_stopped"));
        }
        Ok(open)
    }
    pub(super) fn operation(&self) -> Result<DispatchLease> {
        let mut count = self
            .dispatch
            .try_lock()
            .map_err(|_| crate::Error("team_controller_selection_busy"))?;
        drop(self.lock_open()?);
        *count += 1;
        Ok(DispatchLease(self.dispatch.clone()))
    }
    pub(super) fn quiesce(&self) -> Result<std::sync::MutexGuard<'_, usize>> {
        let count = self
            .dispatch
            .try_lock()
            .map_err(|_| crate::Error("team_controller_selection_busy"))?;
        require(*count == 0, "team_controller_selection_busy")?;
        drop(self.lock_open()?);
        Ok(count)
    }
    fn release(
        &self,
        ipc: &mut UnixStream,
        unit: &ControlUnit,
        clock: &Clock,
        checkpoint: &Checkpoint,
    ) -> Result<()> {
        let open = self
            .open
            .lock()
            .map_err(|_| crate::Error("team_controller_owner_unavailable"))?;
        require(*open && !self.stop.is_closed(), "team_controller_stopped")?;
        unit.check()?;
        let now = clock.now()?;
        require(
            checkpoint.started_at_unix_ms <= now && now <= checkpoint.deadline_unix_ms,
            "team_controller_deadline",
        )?;
        // This single nonblocking byte is the execution linearization point.
        // Stop uses this SAME mutex before any publication, wait, or cleanup.
        self.latch_attempted.store(true, Ordering::Release);
        ipc.write_all(b"R")?;
        Ok(())
    }
}
pub(super) enum Clock {
    System,
    Elapsed {
        wall: u64,
        start: Instant,
    },
    #[cfg(test)]
    Controlled(Arc<std::sync::atomic::AtomicU64>),
}
impl Clock {
    pub(super) fn now(&self) -> Result<u64> {
        let now = match self {
            Self::Elapsed { wall, start } => wall
                .checked_add(
                    start
                        .elapsed()
                        .as_millis()
                        .try_into()
                        .map_err(|_| crate::Error("team_controller_overflow"))?,
                )
                .ok_or(crate::Error("team_controller_overflow"))?,
            Self::System => std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_err(|_| crate::Error("team_controller_clock_regression"))?
                .as_millis()
                .try_into()
                .map_err(|_| crate::Error("team_controller_overflow"))?,
            #[cfg(test)]
            Self::Controlled(now) => now.load(std::sync::atomic::Ordering::Acquire),
        };
        require(now <= SAFE, "team_controller_overflow")?;
        Ok(now)
    }
}

/// Trusted host selection is not Plan deserialization. Its executable is an
/// already-open selected descriptor; bootstrap wiring remains test-only.
pub(crate) struct TrustedRunSelection {
    pub(super) journal: Journal,
    pub plan: Plan,
    executable: File,
    executable_identity: (u64, u64, u64, std::time::SystemTime),
    executable_ref: ExactRef,
    clock: Clock,
    delegation: Option<super::dispatcher::Delegation>,
    cancellation: Option<Arc<super::dispatcher::CancelPort>>,
    finalization: Option<super::resource_join::FinalizationBinding>,
    batch_transfer: Option<File>,
    #[cfg(test)]
    fixture_inventory: std::path::PathBuf,
    #[cfg(test)]
    fixture_lineage: Option<std::path::PathBuf>,
    #[cfg(test)]
    fixture_native: bool,
    #[cfg(test)]
    selected_domain: Option<crate::coordination::native::authority_domain::DomainCapability>,
    #[cfg(test)]
    directory: Option<crate::coordination::native::EnrolledJournalDirectory>,
    #[cfg(test)]
    fixture_collision: bool,
    #[cfg(test)]
    fixture_missing_fd: Option<i32>,
    #[cfg(test)]
    fixture_start_delay: Duration,
}
pub(super) struct DispatcherActivation {
    pub delegation: super::dispatcher::Delegation,
    pub finalization: super::resource_join::FinalizationBinding,
    pub cancellation: Arc<super::dispatcher::CancelPort>,
    pub original_anchor: Instant,
    pub batch_lock: File,
}
impl TrustedRunSelection {
    #[cfg(test)]
    pub(super) fn controlled_inventory(&self) -> &std::path::Path {
        &self.fixture_inventory
    }
    pub(super) fn dispatcher_activation(
        &mut self,
        now: u64,
        activation: DispatcherActivation,
        unit: &ControlUnit,
    ) -> Result<()> {
        let DispatcherActivation {
            delegation,
            finalization,
            cancellation,
            original_anchor,
            batch_lock,
        } = activation;
        require(
            self.delegation.is_none() && self.finalization.is_none(),
            "dispatcher_selection_spent",
        )?;
        require(
            delegation.root == self.journal.root()
                && delegation.plan == reference(Domain::Plan, &self.plan)?
                && now >= delegation.from
                && now <= delegation.through,
            "dispatcher_activation_scope",
        )?;
        delegation.validate_files_with_unit(unit)?;
        self.clock = Clock::Elapsed {
            wall: delegation.from,
            start: original_anchor,
        };
        self.delegation = Some(delegation);
        self.finalization = Some(finalization);
        self.cancellation = Some(cancellation);
        self.batch_transfer = Some(batch_lock);
        Ok(())
    }
    #[cfg(test)]
    pub(super) fn controlled(
        journal: Journal,
        plan: Plan,
        inventory: std::path::PathBuf,
        clock: Arc<std::sync::atomic::AtomicU64>,
    ) -> Result<Self> {
        let _ = crate::coordination::native::controlled_witness_backend()?;
        let selected_at = Instant::now();
        plan.validate()?;
        super::budget::enroll_limits(&plan.limits)?;
        let executable = File::open("/proc/self/exe")?;
        let m = executable.metadata()?;
        require(
            m.is_file() && m.nlink() == 1 && m.len() <= 1024 * 1024 * 1024,
            "team_controller_executable",
        )?;
        // The test host pins the exact immutable test-build descriptor, not PATH
        // or an installed binary. NativeProfile qualification is not implied.
        let executable_ref = {
            let mut reader = executable.try_clone()?;
            use sha2::{Digest, Sha256};
            let mut hash = Sha256::new();
            let mut chunk = [0; 16384];
            let mut count = 0u64;
            loop {
                let n = reader.read(&mut chunk)?;
                if n == 0 {
                    break;
                }
                count += n as u64;
                require(count <= m.len(), "team_controller_executable")?;
                hash.update(&chunk[..n]);
            }
            let sha256 = format!("{:x}", hash.finalize());
            let after = executable.metadata()?;
            require(
                count == m.len()
                    && after.len() == m.len()
                    && after.modified()? == m.modified()?
                    && after.dev() == m.dev()
                    && after.ino() == m.ino(),
                "team_controller_executable",
            )?;
            ExactRef {
                id: sha256.clone(),
                sha256,
            }
        };
        eprintln!(
            "T_SELECT test={} executable_bytes={} elapsed_us={}",
            std::thread::current().name().unwrap_or("unnamed"),
            m.len(),
            selected_at.elapsed().as_micros()
        );
        Ok(Self {
            journal,
            plan,
            executable,
            executable_identity: (m.dev(), m.ino(), m.len(), m.modified()?),
            executable_ref,
            clock: Clock::Controlled(clock),
            delegation: None,
            cancellation: None,
            finalization: None,
            batch_transfer: None,
            fixture_inventory: inventory,
            fixture_lineage: None,
            fixture_native: false,
            selected_domain: None,
            directory: None,
            fixture_collision: false,
            fixture_missing_fd: None,
            fixture_start_delay: Duration::ZERO,
        })
    }
    #[cfg(test)]
    pub(super) fn with_lineage_source(mut self, source: std::path::PathBuf) -> Self {
        self.fixture_lineage = Some(source);
        self
    }
    #[cfg(test)]
    pub(super) fn with_native_program(
        mut self,
        selected_domain: crate::coordination::native::authority_domain::DomainCapability,
    ) -> Result<Self> {
        selected_domain.immutable_transfer()?;
        self.fixture_native = true;
        self.selected_domain = Some(selected_domain);
        Ok(self)
    }
    #[cfg(test)]
    pub(super) fn with_journal_directory(
        mut self,
        cap: crate::coordination::native::EnrolledJournalDirectory,
    ) -> Result<Self> {
        cap.matches_scope(
            self.journal.root(),
            &self.plan.workspace_binding,
            &self.plan.coordination_authority_id,
        )?;
        self.directory = Some(cap);
        Ok(self)
    }
    #[cfg(test)]
    pub(crate) fn with_colliding_directory_sources(mut self) -> Result<Self> {
        require(
            self.directory.is_some(),
            "team_controller_directory_transport",
        )?;
        self.fixture_collision = true;
        Ok(self)
    }
    #[cfg(test)]
    pub(crate) fn controlled_missing_resource(mut self, fd: i32) -> Self {
        assert!([190, 191, 192, 193, 198, 199].contains(&fd));
        self.fixture_missing_fd = Some(fd);
        self
    }
    #[cfg(test)]
    pub(crate) fn controlled_start_delay(mut self, delay: Duration) -> Self {
        self.fixture_start_delay = delay;
        self
    }
    #[cfg(test)]
    pub(super) fn directory_requested(&self) -> bool {
        self.directory.is_some()
    }
    fn command(
        &self,
        _child_ipc: &UnixStream,
        _finalization: Option<&UnixStream>,
    ) -> Result<Command> {
        #[cfg(test)]
        if self.fixture_native {
            self.selected_domain
                .as_ref()
                .ok_or(crate::Error("selected_bootstrap_absent"))?
                .immutable_transfer()?;
            require(self.directory.is_some(), "selected_bootstrap_root")?;
        }
        let m = self.executable.metadata()?;
        require(
            m.is_file()
                && m.nlink() == 1
                && (m.dev(), m.ino(), m.len(), m.modified()?) == self.executable_identity,
            "team_controller_executable",
        )?;
        #[cfg(test)]
        let resources = {
            // Duplicate EVERY source in the parent, before dup2 can overwrite
            // any selected source (including the executable's /proc fd path).
            let mut files = vec![
                (CHILD_FD, duplicate_resource(_child_ipc)?),
                (HOST_EXECUTABLE_FD, duplicate_resource(&self.executable)?),
            ];
            if let Some(cap) = &self.directory {
                cap.matches_scope(
                    self.journal.root(),
                    &self.plan.workspace_binding,
                    &self.plan.coordination_authority_id,
                )?;
                let (parent, journal, _) = cap.transfer();
                files.push((DIRECTORY_FDS[0], duplicate_resource(parent)?));
                files.push((DIRECTORY_FDS[1], duplicate_resource(journal)?));
            }
            if let Some(finalization) = _finalization {
                files.push((
                    super::resource_join::FINALIZATION_FD,
                    duplicate_resource(finalization)?,
                ));
            }
            if let Some(batch) = &self.batch_transfer {
                files.push((DISPATCH_BATCH_FD, duplicate_resource(batch)?));
            }
            if self.fixture_collision {
                // Isolated collision regression only. Never overwrite a live
                // unrelated descriptor in a shared parent process.
                let targets = [199, 198, 191, 190, 192, 193];
                require(
                    targets[..files.len()]
                        .iter()
                        .all(|fd| unsafe { libc::fcntl(*fd, libc::F_GETFD) } < 0),
                    "team_controller_collision_slots_busy",
                )?;
                let mut colliding = Vec::new();
                for ((target, source), destination) in files.iter().zip(targets) {
                    require(
                        unsafe { libc::dup3(source.as_raw_fd(), destination, libc::O_CLOEXEC) }
                            >= 0,
                        "team_controller_resource_fd",
                    )?;
                    colliding.push((*target, unsafe { File::from_raw_fd(destination) }));
                }
                files = colliding;
            }
            // Sources can be any of the target descriptors, including a socket
            // at the program-path target. Stage ALL again outside that range.
            let files = files
                .iter()
                .map(|(target, source)| Ok((*target, duplicate_resource(source)?)))
                .collect::<Result<Vec<_>>>()?;
            files
        };
        #[cfg(test)]
        let mut cmd = Command::new(format!("/proc/self/fd/{HOST_EXECUTABLE_FD}"));
        #[cfg(not(test))]
        let mut cmd = Command::new(format!("/proc/self/fd/{}", self.executable.as_raw_fd()));
        cmd.env_clear()
            .env("LANG", "C")
            .env("LC_ALL", "C")
            .env("TMPDIR", self.journal.root())
            .current_dir(self.journal.root())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        #[cfg(test)]
        {
            super::publication::experiment()?.forward(&mut cmd);
            cmd.env(
                "COVEN_K_WITNESS_BACKEND",
                crate::coordination::native::controlled_witness_backend()?,
            );
            cmd.args([
                "--exact",
                if self.fixture_native {
                    "coordination::native::tests::durable::imports::services::controller_run::owned_native_child_entry"
                } else if self.fixture_lineage.is_some() {
                    "team_controller::tests::rework::controlled_link_child_entry"
                } else {
                    "team_controller::tests::controlled_child_entry"
                },
                "--nocapture",
                "--quiet",
            ])
            .env("COVEN_T_CONTROLLED_CHILD", "1")
            .env("COVEN_T_CONTROLLED_ROOT", self.journal.root())
            .env("COVEN_T_CONTROLLED_INVENTORY", &self.fixture_inventory);
            if let Some(source) = &self.fixture_lineage {
                cmd.env("COVEN_T_LINEAGE_SOURCE", source);
            }
            if self.fixture_native {
                cmd.stderr(Stdio::inherit());
            }
            if self.directory.is_some() {
                cmd.env("COVEN_T_LIVE_K_DIRECTORY", "1");
            }
            if self.finalization.is_some() {
                cmd.env("COVEN_T_FINALIZATION_FD", "1");
            }
            if self.batch_transfer.is_some() {
                cmd.env("COVEN_T_DISPATCH_BATCH_FD", "1");
            }
            super::measurement::forward(&mut cmd);
        }
        #[cfg(not(test))]
        {
            Err(crate::Error("team_controller_host_unenrolled"))
        }
        #[cfg(test)]
        {
            let missing = self.fixture_missing_fd;
            // SAFETY: pre_exec performs only async-signal-safe descriptor syscalls.
            // The owned IPC endpoint stays alive through spawn; no global fd state.
            unsafe {
                cmd.pre_exec(move || {
                    for (target, source) in &resources {
                        if libc::dup2(source.as_raw_fd(), *target) < 0
                            || libc::fcntl(*target, libc::F_SETFD, 0) < 0
                        {
                            return Err(std::io::Error::last_os_error());
                        }
                    }
                    if let Some(fd) = missing {
                        libc::close(fd);
                    }
                    Ok(())
                });
            }
            Ok(cmd)
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StartBinding {
    plan_ref: ExactRef,
    handle_ref: ExactRef,
    request_id: String,
    secret: [u8; 32],
    deadline_monotonic_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    finalization: Option<super::resource_join::FinalizationBinding>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    delegation: Option<super::dispatcher::Delegation>,
    #[serde(default, skip_serializing_if = "absent_flag")]
    batch_transfer: bool,
    #[cfg(test)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    directory: Option<crate::coordination::native::DirectoryTransfer>,
}
impl Drop for StartBinding {
    fn drop(&mut self) {
        self.secret.fill(0);
    }
}

pub(super) struct OwnedHost {
    child: Option<Child>,
    ipc: Option<UnixStream>,
    pub gate: ExecutionGate,
    pub handle: Handle,
    pub released: bool,
    binding: HostBinding,
    owner_ref: Option<ExactRef>,
    deadline_monotonic_ms: u64,
    last_wall: u64,
    finalization: Option<super::resource_join::FinalizationReceiver>,
    finalized: Option<bool>,
}
/// Live-only external Host binding. Its opaque Ref resolves only through this
/// owned scope, never through a serialized Owner or an executable/PID lookup.
struct HostBinding {
    reference: ExactRef,
    executable_ref: ExactRef,
    executable_identity: (u64, u64, u64, std::time::SystemTime),
    ipc_fd: i32,
}
pub(super) struct OwnedChildFinalized {
    success: bool,
    latch: LatchDisposition,
}
#[derive(Clone, Copy)]
enum LatchDisposition {
    NeverAttempted,
    Attempted,
}
impl OwnedChildFinalized {
    pub(super) fn success(&self) -> bool {
        self.success
    }
    pub(super) fn latch_attempted(&self) -> bool {
        matches!(self.latch, LatchDisposition::Attempted)
    }
    #[cfg(test)]
    pub(super) fn unit_protocol_only(success: bool, latch_attempted: bool) -> Self {
        Self {
            success,
            latch: if latch_attempted {
                LatchDisposition::Attempted
            } else {
                LatchDisposition::NeverAttempted
            },
        }
    }
}
impl OwnedHost {
    pub(super) fn retire_original(&mut self) -> Result<super::resource_join::ClosedOwnedScope> {
        self.close();
        let remaining =
            Duration::from_millis(self.deadline_monotonic_ms.saturating_sub(monotonic_ms()?))
                .min(super::budget::cleanup_bound());
        let deadline = Instant::now() + remaining;
        loop {
            if let Some(closed) = self.poll_closed_scope()? {
                return Ok(closed);
            }
            require(
                Instant::now() < deadline,
                "dispatcher_retirement_resources_unknown",
            )?;
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    #[cfg(test)]
    pub(super) fn child_finalized(&self) -> bool {
        self.finalized.is_some()
    }
    #[cfg(test)]
    pub(super) fn controlled_exit_success(&self) -> Option<bool> {
        self.finalized
    }
    pub(super) fn poll_closed_scope(
        &mut self,
    ) -> Result<Option<super::resource_join::ClosedOwnedScope>> {
        if self.finalized.is_none() {
            if let Some(child) = self.child.as_mut() {
                if let Some(status) = child.try_wait()? {
                    self.finalized = Some(status.success());
                    self.child.take();
                }
            }
        }
        let Some(success) = self.finalized else {
            return Ok(None);
        };
        self.close();
        self.finalization
            .as_mut()
            .ok_or(crate::Error("dispatcher_no_finalization_custody"))?
            .poll(&OwnedChildFinalized {
                success,
                latch: if self.gate.latch_attempted() {
                    LatchDisposition::Attempted
                } else {
                    LatchDisposition::NeverAttempted
                },
            })
    }
    #[cfg(test)]
    pub(super) fn lose_controlled_child(&mut self) {
        if let Some(mut child) = self.child.take() {
            child.kill().unwrap();
            child.wait().unwrap();
        }
    }
    /// Borrowed only from the actual released Child, never from a Handle lookup
    /// or a reconstructed StartPermit. The child retains the original batch lock.
    #[cfg(test)]
    pub(super) fn selection_check(
        &mut self,
        checkpoint: &Checkpoint,
        limits: &Limits,
        now: u64,
        unit: &ControlUnit,
    ) -> Result<()> {
        unit.check()?;
        require(
            self.live_for(&self.handle.clone(), &checkpoint.owner_ref)
                && checkpoint.handle_ref == Some(reference(Domain::Handle, &self.handle)?)
                && !checkpoint.stop_requested
                && now >= self.last_wall
                && now >= checkpoint.started_at_unix_ms
                && checkpoint.deadline_unix_ms.saturating_sub(now)
                    >= super::budget::admit_floor(limits)?.as_millis() as u64
                && self.deadline_monotonic_ms.saturating_sub(monotonic_ms()?)
                    >= super::budget::admit_floor(limits)?.as_millis() as u64,
            "team_controller_owner_unavailable",
        )?;
        self.last_wall = now;
        drop(self.gate.lock_open()?);
        Ok(())
    }
    pub(super) fn live_for(&mut self, handle: &Handle, owner_ref: &Option<ExactRef>) -> bool {
        self.handle == *handle
            && self.owner_ref == *owner_ref
            && self.owner_ref.is_some()
            && self.released
            && !self.gate.stop.is_closed()
            && self.is_active().unwrap_or(false)
    }
    pub(super) fn is_active(&mut self) -> Result<bool> {
        match self.child.as_mut() {
            Some(child) => Ok(child.try_wait()?.is_none()),
            None => Ok(false),
        }
    }
    pub(super) fn close(&mut self) {
        self.gate.close();
        if let Some(ipc) = self.ipc.take() {
            #[cfg(all(test, unix))]
            let initiated = super::measurement::now();
            let _shutdown_result = ipc.shutdown(std::net::Shutdown::Both);
            #[cfg(all(test, unix))]
            {
                let completed = super::measurement::now();
                super::measurement::point_at(
                    super::measurement::Metric::ParentIpcShutdownInitiated,
                    initiated,
                    super::measurement::Status::Ok,
                );
                super::measurement::point_at(
                    super::measurement::Metric::ParentIpcShutdownCompleted,
                    completed,
                    if _shutdown_result.is_ok() {
                        super::measurement::Status::Ok
                    } else {
                        super::measurement::Status::Error
                    },
                );
            }
        }
    }
    pub(super) fn cleanup(&mut self, deadline: Instant) -> Result<()> {
        self.close();
        let Some(child) = self.child.as_mut() else {
            return Ok(());
        };
        let kill_at = deadline
            .checked_sub(Duration::from_millis(250))
            .unwrap_or(deadline);
        let mut killed = false;
        loop {
            if let Some(status) = child.try_wait()? {
                self.finalized = Some(status.success());
                self.child.take();
                return Ok(());
            }
            if Instant::now() >= kill_at && !killed {
                child.kill()?;
                killed = true;
            }
            require(
                Instant::now() < deadline,
                "team_controller_stop_unconfirmed",
            )?;
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    pub(super) fn stop(
        &mut self,
        journal: &Journal,
        request: Request,
        unit: &ControlUnit,
        io: &impl OwnershipLogIo,
    ) -> (Result<MutationResult>, Result<()>) {
        self.close();
        // Publication failure (including an unrelated pending stage) cannot skip
        // cleanup. The caller supplies a fresh cancellation-only unit, not the
        // now-closed execution unit.
        let publication = (|| {
            require(
                request.operation == Operation::Stop,
                "team_controller_schema",
            )?;
            let guard = unit.guard(journal.root())?;
            let h = journal.load_with_unit(&guard, unit)?;
            let mut checkpoint = h
                .latest
                .ok_or(crate::Error("team_controller_authority_unknown"))?;
            drop(guard);
            checkpoint.revision = request
                .expected_revision
                .checked_add(1)
                .filter(|v| *v <= SAFE)
                .ok_or(crate::Error("team_controller_overflow"))?;
            if checkpoint.phase != Phase::Completed {
                checkpoint.phase = Phase::Stopping;
                checkpoint.stop_requested = true;
                checkpoint.next_gate = "owned-cleanup".into();
            }
            journal.apply(
                Record {
                    request: request.into(),
                    checkpoint,
                    handle: None,
                    claim: None,
                    owner: None,
                    cleanup_scope: None,
                },
                unit,
                io,
            )
        })();
        // The original released child owns the finite native prefix/wait/suffix.
        // The two-second resource reap allowance is NOT that native allowance.
        // No stored Handle, foreign scope or expired execution window renews it.
        let remaining = monotonic_ms().map(|now| {
            Duration::from_millis(self.deadline_monotonic_ms.saturating_sub(now))
                .min(super::budget::cleanup_bound())
        });
        let cleanup = remaining.and_then(|remaining| {
            let native_end = Instant::now() + remaining;
            while self.released && Instant::now() < native_end && self.is_active()? {
                std::thread::sleep(Duration::from_millis(10));
            }
            self.cleanup(Instant::now() + Duration::from_secs(2))
        });
        (publication, cleanup)
    }
}
impl Drop for OwnedHost {
    fn drop(&mut self) {
        self.close();
        if self.finalization.is_some() && self.gate.latch_attempted() {
            // Owner loss revokes immediately but still gives the ORIGINAL child
            // its existing cleanup horizon to retire actual owned descendants.
            // This wait never consumes a receipt or clears an occupancy fence.
            let end = Instant::now()
                + monotonic_ms()
                    .map(|now| {
                        Duration::from_millis(self.deadline_monotonic_ms.saturating_sub(now))
                            .min(super::budget::cleanup_bound())
                    })
                    .unwrap_or(Duration::ZERO);
            while Instant::now() < end {
                match self.child.as_mut().map(Child::try_wait) {
                    Some(Ok(Some(_))) => {
                        self.child.take();
                        break;
                    }
                    Some(Ok(None)) => std::thread::sleep(Duration::from_millis(10)),
                    _ => break,
                }
            }
        }
        if let Some(mut child) = self.child.take() {
            // Final ownership fallback, not native termination evidence. Kernel
            // stalls can defeat any cooperative deadline, including reap.
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

pub(super) fn start(
    selection: &TrustedRunSelection,
    request: Request,
    io: &impl OwnershipLogIo,
) -> Result<(MutationResult, Option<OwnedHost>)> {
    start_with(selection, request, io, |_| Ok(()))
}

/// Incremental original-child startup for the private dispatcher. Metadata
/// publication may perform real synchronous I/O, but socket readiness never
/// sleeps/joins another team or renews the ORIGINAL startup unit.
pub(super) struct QueuedStart {
    owned: Option<OwnedHost>,
    ipc: Option<UnixStream>,
    bytes: Vec<u8>,
    sent: usize,
    ready: Vec<u8>,
    owner: Record,
    claim: Claim,
    unit: ControlUnit,
    decision: MutationResult,
    confirmed: bool,
    finished: bool,
}
impl QueuedStart {
    pub(super) fn begin(selection: &mut TrustedRunSelection, key: String) -> Result<Self> {
        let gate = ExecutionGate::new();
        let cancel = selection
            .cancellation
            .as_ref()
            .ok_or(crate::Error("dispatcher_cancel_port_missing"))?;
        cancel.bind_gate(&gate)?;
        let unit = ControlUnit::new(
            Instant::now() + Duration::from_millis(selection.plan.limits.start_wait_ms),
            gate.stop.clone(),
        )?;
        #[cfg(test)]
        if !selection.fixture_start_delay.is_zero() {
            std::thread::sleep(selection.fixture_start_delay);
            unit.check()?;
        }
        require(
            selection.journal.lookup(&key, &unit)?.is_none(),
            "dispatcher_run_already_spent",
        )?;
        let revision = {
            let guard = unit.guard(selection.journal.root())?;
            selection.journal.load_with_unit(&guard, &unit)?.frames
        };
        let now = selection.clock.now()?;
        let request = Request {
            contract: CONTRACT.into(),
            authority_id: selection.plan.authority_id.clone(),
            request_id: key.clone(),
            expected_revision: revision,
            at_unix_ms: now,
            operation: Operation::Run,
            payload: RequestPayload::Run(PlanSelector {
                plan_ref: reference(Domain::Plan, &selection.plan)?,
            }),
        };
        let deadline_monotonic_ms = monotonic_ms()?
            .checked_add(selection.plan.limits.batch_ms)
            .filter(|n| *n <= SAFE)
            .ok_or(crate::Error("team_controller_overflow"))?;
        let (record, secret) = starting(&selection.plan, request)?;
        let handle = record.handle.clone().unwrap();
        let claim = record.claim.clone().unwrap();
        let (ipc, child_ipc) = UnixStream::pair()?;
        ipc.set_nonblocking(true)?;
        cancel.bind_ipc(&ipc)?;
        let scope = n::raw_sha256(&random()?);
        let binding = HostBinding {
            reference: ExactRef {
                id: scope.clone(),
                sha256: scope,
            },
            executable_ref: selection.executable_ref.clone(),
            executable_identity: selection.executable_identity,
            ipc_fd: ipc.as_raw_fd(),
        };
        let owner = owner_record(&record, &binding.reference, "0".repeat(64), now)?;
        let (decision, permit) = selection.journal.start(
            record,
            secret,
            &owner,
            &unit,
            &crate::storage::SystemEvidenceIo,
        )?;
        let permit = permit.ok_or(crate::Error("dispatcher_start_not_fresh"))?;
        let (child, bytes, finalization) = spawn_once(
            selection,
            &child_ipc,
            permit,
            key,
            deadline_monotonic_ms,
            &unit,
        )?;
        #[cfg(test)]
        if let Some(domain) = &selection.selected_domain {
            crate::coordination::native::bootstrap_transport::send(&ipc, domain, &bytes, &unit)?;
        }
        selection.batch_transfer.take(); // Original child now owns the SAME OFD lock.
        drop(child_ipc);
        let owned = OwnedHost {
            child: child.take(),
            ipc: None,
            gate,
            handle,
            binding,
            owner_ref: None,
            deadline_monotonic_ms,
            last_wall: now,
            released: false,
            finalization,
            finalized: None,
        };
        Ok(Self {
            owned: Some(owned),
            ipc: Some(ipc),
            bytes,
            sent: 0,
            ready: Vec::with_capacity(128),
            owner,
            claim,
            unit,
            decision,
            confirmed: false,
            finished: false,
        })
    }
    pub(super) fn poll(&mut self, selection: &TrustedRunSelection) -> Result<bool> {
        self.unit.check()?;
        let ipc = self
            .ipc
            .as_mut()
            .ok_or(crate::Error("dispatcher_start_spent"))?;
        if self.sent <= self.bytes.len() {
            let bytes = if self.sent == self.bytes.len() {
                b"\n".as_slice()
            } else {
                &self.bytes[self.sent..]
            };
            match ipc.write(bytes) {
                Ok(0) => return Err(crate::Error("team_controller_ipc")),
                Ok(n) => self.sent += n,
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => return Ok(false),
                Err(e) => return Err(e.into()),
            }
            self.unit.check()?;
            if self.sent <= self.bytes.len() {
                return Ok(false);
            }
        }
        if !self.ready.ends_with(b"\n") {
            let mut byte = [0];
            for _ in 0..128 {
                match ipc.read(&mut byte) {
                    Ok(0) => return Err(crate::Error("team_controller_ipc")),
                    Ok(_) => {
                        require(self.ready.len() < 128, "team_controller_ipc_limit")?;
                        self.ready.push(byte[0]);
                        if byte[0] == b'\n' {
                            break;
                        }
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => return Ok(false),
                    Err(e) => return Err(e.into()),
                }
            }
            if !self.ready.ends_with(b"\n") {
                return Ok(false);
            }
        }
        require(
            self.ready == format!("ready:{}\n", n::raw_sha256(&self.bytes)).as_bytes(),
            "team_controller_readiness",
        )?;
        let owned = self.owned.as_mut().unwrap();
        if !self.confirmed {
            let now = selection.clock.now()?;
            self.owner = owner_record_from_parts(
                &owned.handle,
                &self.claim,
                &self.owner.checkpoint,
                &owned.binding.reference,
                n::raw_sha256(&self.bytes),
                now,
            )?;
            let result = selection.journal.apply(
                self.owner.clone(),
                &self.unit,
                &crate::storage::SystemEvidenceIo,
            )?;
            require(
                result.durability == Durability::Committed,
                "team_controller_storage_uncertain",
            )?;
            self.confirmed = true;
            owned.owner_ref = self.owner.checkpoint.owner_ref.clone();
            if let (Some(receiver), Some(owner)) = (&mut owned.finalization, &owned.owner_ref) {
                receiver.owner(owner.clone());
            }
        }
        self.unit.check()?;
        owned
            .gate
            .release(ipc, &self.unit, &selection.clock, &self.owner.checkpoint)?;
        owned.released = true;
        owned.ipc = self.ipc.take();
        selection.journal.bind_gate(owned.gate.clone());
        self.finished = true;
        self.bytes.fill(0);
        Ok(true)
    }
    pub(super) fn into_owned(mut self) -> OwnedHost {
        if !self.finished {
            if let Some(owned) = &mut self.owned {
                owned.gate.close();
            }
            self.ipc.take();
        }
        self.bytes.fill(0);
        self.owned.take().unwrap()
    }
}
impl Drop for QueuedStart {
    fn drop(&mut self) {
        self.bytes.fill(0);
    }
}
fn start_with(
    selection: &TrustedRunSelection,
    request: Request,
    io: &impl OwnershipLogIo,
    before_owner: impl FnOnce(&ExecutionGate) -> Result<()>,
) -> Result<(MutationResult, Option<OwnedHost>)> {
    #[cfg(test)]
    super::publication::experiment()?;
    #[cfg(test)]
    let tracing_start = Instant::now();
    #[cfg(test)]
    let trace = |stage: &str| {
        eprintln!(
            "T_START test={} stage={stage} elapsed_us={}",
            std::thread::current().name().unwrap_or("unnamed"),
            tracing_start.elapsed().as_micros()
        );
    };
    let gate = ExecutionGate::new();
    if let Some(cancel) = &selection.cancellation {
        cancel.bind_gate(&gate)?;
    }
    let unit = ControlUnit::new(
        Instant::now() + Duration::from_millis(selection.plan.limits.start_wait_ms),
        gate.stop.clone(),
    )?;
    // Original key lookup is first: no clock/profile/readiness or generation
    // renewal occurs when recovering handle DATA.
    if let Some(prior) = selection.journal.lookup(&request.request_id, &unit)? {
        require(
            prior.receipt.request_sha256
                == reference(Domain::Request, &JournalRequest::from(request.clone()))?.sha256,
            "team_controller_key_conflict",
        )?;
        return Ok((prior, None));
    }
    #[cfg(test)]
    trace("lookup");
    require(
        request.operation == Operation::Run && request.at_unix_ms == selection.clock.now()?,
        "team_controller_clock_regression",
    )?;
    super::budget::enroll_limits(&selection.plan.limits)?;
    let deadline_monotonic_ms = monotonic_ms()?
        .checked_add(selection.plan.limits.batch_ms)
        .filter(|v| *v <= SAFE)
        .ok_or(crate::Error("team_controller_overflow"))?;
    let (record, secret) = starting(&selection.plan, request)?;
    let handle = record.handle.clone().unwrap();
    let claim = record.claim.clone().unwrap();
    let (mut ipc, child_ipc) = UnixStream::pair()?;
    ipc.set_nonblocking(true)?;
    if let Some(cancel) = &selection.cancellation {
        cancel.bind_ipc(&ipc)?;
    }
    let scope_key = n::raw_sha256(&random()?);
    let scope_binding = HostBinding {
        reference: ExactRef {
            id: scope_key.clone(),
            sha256: scope_key,
        },
        executable_ref: selection.executable_ref.clone(),
        executable_identity: selection.executable_identity,
        ipc_fd: ipc.as_raw_fd(),
    };
    let mut owner_record = owner_record(
        &record,
        &scope_binding.reference,
        "0".repeat(64),
        record.request.at_unix_ms,
    )?;
    let (decision, permit) = selection
        .journal
        .start(record, secret, &owner_record, &unit, io)?;
    #[cfg(test)]
    trace("start-confirmed");
    let Some(permit) = permit else {
        gate.close();
        return Ok((decision, None));
    };
    let (child, mut bytes, finalization) = spawn_once(
        selection,
        &child_ipc,
        permit,
        decision.receipt.request_id.clone(),
        deadline_monotonic_ms,
        &unit,
    )?;
    #[cfg(test)]
    if let Some(domain) = &selection.selected_domain {
        crate::coordination::native::bootstrap_transport::send(&ipc, domain, &bytes, &unit)?;
    }
    #[cfg(test)]
    trace("spawned");
    drop(child_ipc);
    let mut owned = OwnedHost {
        child: child.take(),
        ipc: None,
        gate: gate.clone(),
        handle: handle.clone(),
        released: false,
        binding: scope_binding,
        owner_ref: None,
        deadline_monotonic_ms,
        last_wall: owner_record.request.at_unix_ms,
        finalization,
        finalized: None,
    };
    let release = (|| {
        send(&mut ipc, &bytes, &unit)?;
        send(&mut ipc, b"\n", &unit)?;
        let ready = receive(&mut ipc, 128, &unit)?;
        #[cfg(test)]
        trace("ready");
        require(
            ready == format!("ready:{}", n::raw_sha256(&bytes)).as_bytes(),
            "team_controller_readiness",
        )?;
        before_owner(&gate)?;
        unit.check()?;
        let now = selection.clock.now()?;
        require(
            now >= owner_record.request.at_unix_ms,
            "team_controller_clock_regression",
        )?;
        owner_record = owner_record_from_parts(
            &handle,
            &claim,
            &owner_record.checkpoint,
            &owned.binding.reference,
            n::raw_sha256(&bytes),
            now,
        )?;
        let confirmed = selection.journal.apply(owner_record.clone(), &unit, io)?;
        #[cfg(test)]
        trace("owner-confirmed");
        require(
            confirmed.durability == Durability::Committed,
            "team_controller_storage_uncertain",
        )?;
        require(
            owned.binding.ipc_fd == ipc.as_raw_fd()
                && owned.binding.executable_ref == selection.executable_ref
                && owned.binding.executable_identity == selection.executable_identity,
            "team_controller_owner_unavailable",
        )?;
        owned.owner_ref = owner_record.checkpoint.owner_ref.clone();
        if let (Some(receiver), Some(owner)) = (&mut owned.finalization, &owned.owner_ref) {
            receiver.owner(owner.clone());
        }
        gate.release(&mut ipc, &unit, &selection.clock, &owner_record.checkpoint)?;
        owned.released = true;
        Ok(())
    })();
    if let Err(error) = release {
        #[cfg(test)]
        trace("release-failed");
        gate.close();
        bytes.fill(0);
        drop(ipc);
        if selection.finalization.is_some() {
            // Preserve actual inert/uncertain owned custody for the dispatcher.
            // released=false is NOT a no-execution proof; latch_attempted is.
            return Ok((decision, Some(owned)));
        }
        owned.cleanup(Instant::now() + Duration::from_secs(2))?;
        return Err(error);
    }
    owned.ipc = Some(ipc);
    selection.journal.bind_gate(gate.clone());
    #[cfg(test)]
    trace("released");
    bytes.fill(0);
    // Both decisions were confirmed already. No new lock wait or batch join
    // belongs between latch release and returning this historical handle data.
    let mut result = decision;
    result.handle = Some(handle);
    Ok((result, Some(owned)))
}

fn spawn_once(
    selection: &TrustedRunSelection,
    ipc: &UnixStream,
    permit: StartPermit,
    request_id: String,
    deadline_monotonic_ms: u64,
    unit: &ControlUnit,
) -> Result<(
    SpawnedChild,
    Vec<u8>,
    Option<super::resource_join::FinalizationReceiver>,
)> {
    require(
        permit.valid() && permit.handle.plan_ref == reference(Domain::Plan, &selection.plan)?,
        "team_controller_owner_unavailable",
    )?;
    let binding = StartBinding {
        plan_ref: permit.handle.plan_ref.clone(),
        handle_ref: reference(Domain::Handle, &permit.handle)?,
        request_id,
        secret: permit.binding_secret(),
        deadline_monotonic_ms,
        finalization: selection.finalization.clone(),
        delegation: selection.delegation.clone(),
        batch_transfer: selection.batch_transfer.is_some(),
        #[cfg(test)]
        directory: selection.directory.as_ref().map(|cap| cap.transfer().2),
    };
    let mut bytes = encode(&binding)?;
    require(bytes.len() <= START_BINDING_LIMIT, "team_controller_schema")?;
    let pair = selection
        .finalization
        .as_ref()
        .map(|_| UnixStream::pair())
        .transpose()?;
    let finalization = match (&selection.finalization, &pair) {
        (Some(binding), Some((parent, _))) => {
            Some(super::resource_join::FinalizationReceiver::new(
                parent.try_clone()?,
                binding.clone(),
                reference(Domain::Handle, &permit.handle)?,
                reference(Domain::Claim, &permit.claim)?,
            )?)
        }
        _ => None,
    };
    let mut command = selection.command(ipc, pair.as_ref().map(|(_, child)| child))?;
    unit.check()?;
    // Move-only permit is consumed by this exact one-invocation gateway, even
    // when spawning fails. The child remains inert until Owner confirmation.
    let child = match command.spawn() {
        Ok(child) => SpawnedChild(Some(child)),
        Err(error) => {
            bytes.fill(0);
            return Err(error.into());
        }
    };
    Ok((child, bytes, finalization))
}
/// Installed at the spawn return, before tracing, checks or other fallible work.
struct SpawnedChild(Option<Child>);
impl SpawnedChild {
    fn take(mut self) -> Option<Child> {
        self.0.take()
    }
}
impl Drop for SpawnedChild {
    fn drop(&mut self) {
        if let Some(mut child) = self.0.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

pub(super) fn random() -> Result<[u8; 32]> {
    use ring::rand::SecureRandom;
    let mut bytes = [0; 32];
    ring::rand::SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| crate::Error("team_controller_owner_unavailable"))?;
    Ok(bytes)
}
pub(super) fn starting(plan: &Plan, request: Request) -> Result<(Record, [u8; 32])> {
    let request: JournalRequest = request.into();
    schema::request(&request)?;
    let plan_ref = reference(Domain::Plan, plan)?;
    require(
        request.authority_id == plan.authority_id
            && matches!(&request.payload,
        JournalPayload::Run(p) if p.plan_ref == plan_ref),
        "team_controller_binding",
    )?;
    let secret = random()?;
    let handle = Handle {
        contract: CONTRACT.into(),
        authority_id: plan.authority_id.clone(),
        run_id: plan.run_id.clone(),
        plan_ref: plan_ref.clone(),
        owner_generation: n::raw_sha256(&random()?),
    };
    let handle_ref = reference(Domain::Handle, &handle)?;
    let claim = Claim {
        handle_ref: handle_ref.clone(),
        cleanup_scope_ref: None,
        kind: ClaimKind::Start,
        caller: None,
        request_ref: reference(Domain::Request, &request)?,
        request_sha256: reference(Domain::Request, &request)?.sha256,
        profile_ref: plan.profile_ref.clone(),
        store_binding_ref: None,
        assignment_revision: None,
        secret_sha256: n::raw_sha256(&secret),
    };
    let checkpoint = Checkpoint {
        contract: CONTRACT.into(),
        authority_id: plan.authority_id.clone(),
        plan_ref,
        handle_ref: Some(handle_ref),
        owner_ref: None,
        revision: request
            .expected_revision
            .checked_add(1)
            .filter(|v| *v <= SAFE)
            .ok_or(crate::Error("team_controller_overflow"))?,
        phase: Phase::Starting,
        started_at_unix_ms: request.at_unix_ms,
        deadline_unix_ms: request
            .at_unix_ms
            .checked_add(plan.limits.batch_ms)
            .filter(|v| *v <= SAFE)
            .ok_or(crate::Error("team_controller_overflow"))?,
        stop_requested: false,
        roles: plan
            .roles
            .iter()
            .map(|r| RoleState {
                caller: r.caller.clone(),
                assignment_revision: 0,
                selection: None,
                operations: Operations {
                    reserve: None,
                    admit: None,
                    cancel: None,
                },
                reservation_ref: None,
                admission_ref: None,
                seal_ref: None,
                result_artifact_ref: None,
                evidence_refs: vec![],
                consumption_ref: None,
                verification_ref: None,
                human_decision_ref: None,
            })
            .collect(),
        composition_vector_ref: None,
        report_intent_refs: vec![],
        blockers: vec![],
        next_gate: "owner-confirmation".into(),
    };
    Ok((
        Record {
            request,
            checkpoint,
            handle: Some(handle),
            claim: Some(claim),
            owner: None,
            cleanup_scope: None,
        },
        secret,
    ))
}
pub(super) fn owner_record(
    start: &Record,
    host: &ExactRef,
    ready: String,
    now: u64,
) -> Result<Record> {
    let mut checkpoint = start.checkpoint.clone();
    checkpoint.revision += 2;
    owner_record_from_parts(
        start.handle.as_ref().unwrap(),
        start.claim.as_ref().unwrap(),
        &checkpoint,
        host,
        ready,
        now,
    )
}
fn owner_record_from_parts(
    handle: &Handle,
    claim: &Claim,
    base: &Checkpoint,
    host: &ExactRef,
    ready: String,
    now: u64,
) -> Result<Record> {
    let owner = Owner {
        handle_ref: reference(Domain::Handle, handle)?,
        host_binding_ref: host.clone(),
        start_claim_ref: reference(Domain::Claim, claim)?,
        ready_binding_sha256: ready,
    };
    let mut checkpoint = base.clone();
    checkpoint.owner_ref = Some(reference(Domain::Owner, &owner)?);
    checkpoint.next_gate = "native-pipeline-unconnected".into();
    let payload = CheckpointPayload {
        previous_checkpoint_ref: {
            let mut previous = base.clone();
            previous.revision -= 2;
            previous.owner_ref = None;
            previous.next_gate = "owner-confirmation".into();
            reference(Domain::Checkpoint, &previous)?
        },
        checkpoint: checkpoint.clone(),
        handle: Some(handle.clone()),
        claim: None,
        owner: Some(owner.clone()),
        cleanup_scope: None,
    };
    let request = JournalRequest {
        contract: CONTRACT.into(),
        authority_id: handle.authority_id.clone(),
        request_id: format!("owner-{}", reference(Domain::Handle, handle)?.sha256),
        expected_revision: checkpoint.revision - 1,
        at_unix_ms: now,
        operation: JournalOperation::Checkpoint,
        payload: JournalPayload::Checkpoint(Box::new(payload)),
    };
    Ok(Record {
        request,
        checkpoint,
        handle: Some(handle.clone()),
        claim: None,
        owner: Some(owner),
        cleanup_scope: None,
    })
}
fn send(ipc: &mut UnixStream, bytes: &[u8], unit: &ControlUnit) -> Result<()> {
    let mut sent = 0;
    while sent < bytes.len() {
        unit.check()?;
        match ipc.write(&bytes[sent..]) {
            Ok(0) => return Err(crate::Error("team_controller_ipc")),
            Ok(n) => sent += n,
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => unit.pause()?,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e.into()),
        }
    }
    Ok(())
}
fn receive(ipc: &mut UnixStream, limit: usize, unit: &ControlUnit) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    loop {
        unit.check()?;
        let mut byte = [0];
        match ipc.read(&mut byte) {
            Ok(0) => return Err(crate::Error("team_controller_ipc")),
            Ok(_) if byte[0] == b'\n' => return Ok(bytes),
            Ok(_) => {
                require(bytes.len() < limit, "team_controller_ipc_limit")?;
                bytes.push(byte[0]);
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => unit.pause()?,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e.into()),
        }
    }
}

/// Created only by the original authenticated child after Owner/latch checks.
/// Its batch lock is transferred, never reacquired from stored handle data.
pub(crate) struct OwnedHostContext {
    #[cfg(test)]
    selected_binding: [u8; 32],
    lock: File,
    handle: Handle,
    checkpoint: Checkpoint,
    deadline: Instant,
    gate: ExecutionGate,
    finalization: Option<super::resource_join::FinalizationSender>,
    start_claim: ExactRef,
    report_selection: ExactRef,
    delegation: Option<super::dispatcher::Delegation>,
    #[cfg(test)]
    directory: Option<(
        crate::coordination::native::DirectoryTransfer,
        ReceivedDirectorySlots,
    )>,
    #[cfg(test)]
    directory_taken: bool,
    #[cfg(test)]
    owned_directory: Option<(crate::coordination::native::DirectoryTransfer, File, File)>,
    #[cfg(test)]
    directory_scope: (
        std::path::PathBuf,
        crate::native_delivery::wire::Workspace,
        String,
    ),
    #[cfg(test)]
    bootstrap_deadline: Instant,
    #[cfg(test)]
    bootstrap_stop: Arc<AtomicBool>,
}
/// Only an actual original Owner/latch-authenticated context can construct this.
#[cfg(test)]
pub(crate) struct AuthenticatedSelectionSeal {
    pending: crate::coordination::native::bootstrap_transport::PendingSelection,
    deadline: Instant,
    stop: Arc<AtomicBool>,
    owner_stop: SharedStop,
}
#[cfg(test)]
impl AuthenticatedSelectionSeal {
    pub(crate) fn budget(&self) -> Result<crate::coordination::native::EffectBudget> {
        require(!self.owner_stop.is_closed(), "selected_bootstrap_owner")?;
        crate::coordination::native::EffectBudget::new(self.deadline, self.stop.clone())
    }
    pub(crate) fn consume<T>(
        self,
        adopt: impl FnOnce(
            crate::coordination::native::bootstrap_transport::PendingSelection,
        ) -> Result<T>,
    ) -> Result<T> {
        self.budget()?.check()?;
        let result = adopt(self.pending);
        require(!self.owner_stop.is_closed(), "selected_bootstrap_owner")?;
        crate::coordination::native::EffectBudget::new(self.deadline, self.stop)?.check()?;
        result
    }
}
impl OwnedHostContext {
    #[cfg(test)]
    pub(crate) fn authenticate_selected_domain(
        &self,
        pending: crate::coordination::native::bootstrap_transport::PendingSelection,
        ipc: &UnixStream,
    ) -> Result<AuthenticatedSelectionSeal> {
        let budget = crate::coordination::native::EffectBudget::new(
            self.bootstrap_deadline,
            self.bootstrap_stop.clone(),
        )?;
        drop(self.gate.lock_open()?);
        self.check_control(ipc)?;
        let binding = if let Some((binding, slots)) = &self.directory {
            slots.validate_selection(binding, &self.directory_scope)?;
            binding
        } else if let Some((binding, parent, journal)) = &self.owned_directory {
            binding.validate_bootstrap_files(
                &self.directory_scope.0,
                &self.directory_scope.1,
                &self.directory_scope.2,
                parent,
                journal,
            )?;
            binding
        } else {
            return Err(crate::Error("selected_bootstrap_root"));
        };
        require(
            !self.directory_taken
                && self.checkpoint.owner_ref.is_some()
                && self.checkpoint.handle_ref.as_ref()
                    == Some(&reference(Domain::Handle, &self.handle)?)
                && !self.checkpoint.stop_requested,
            "selected_bootstrap_owner",
        )?;
        pending.validate_context(
            &self.directory_scope.0,
            &self.directory_scope.1,
            &self.directory_scope.2,
            binding.selected_parent_identity(),
            &self.selected_binding,
        )?;
        budget.check()?;
        Ok(AuthenticatedSelectionSeal {
            pending,
            deadline: self.bootstrap_deadline,
            stop: self.bootstrap_stop.clone(),
            owner_stop: self.gate.stop.clone(),
        })
    }
    pub(super) fn check_control(&self, ipc: &UnixStream) -> Result<()> {
        let mut byte = [0u8];
        let count = unsafe {
            libc::recv(
                ipc.as_raw_fd(),
                byte.as_mut_ptr().cast(),
                1,
                libc::MSG_PEEK | libc::MSG_DONTWAIT,
            )
        };
        let available =
            count < 0 && std::io::Error::last_os_error().kind() == std::io::ErrorKind::WouldBlock;
        if !available {
            self.gate.close();
        }
        require(available, "dispatcher_original_control_retired")
    }
    pub(super) fn report_selection(&self) -> ExactRef {
        self.report_selection.clone()
    }
    #[cfg(test)]
    pub(super) fn delegation_unit(&self) -> Result<ControlUnit> {
        ControlUnit::new(self.bootstrap_deadline, self.gate.stop.clone())
    }
    pub(super) fn monitor(&self, ipc: UnixStream) -> Result<StopMonitor> {
        StopMonitor::start(ipc, self.gate.clone(), self.deadline)
    }
    pub(super) fn take_finalization(&mut self) -> Option<super::resource_join::FinalizationSender> {
        self.finalization.take()
    }
    pub(super) fn start_claim(&self) -> ExactRef {
        self.start_claim.clone()
    }
    pub(super) fn delegation(&self) -> Option<&super::dispatcher::Delegation> {
        self.delegation.as_ref()
    }
    #[cfg(test)]
    fn adopt_finalization(
        &mut self,
        binding: super::resource_join::FinalizationBinding,
    ) -> Result<()> {
        use std::os::fd::FromRawFd;
        let fd = super::resource_join::FINALIZATION_FD;
        require(self.finalization.is_none(), "dispatcher_finalization_spent")?;
        let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
        require(
            flags >= 0 && flags & libc::FD_CLOEXEC != 0,
            "dispatcher_finalization_transport",
        )?;
        // SAFETY: only this original Owner/latch-authenticated sealed context
        // consumes the selected fixed slot, once. No env/number-only factory.
        let stream = unsafe { UnixStream::from_raw_fd(fd) };
        require(
            stream.peer_addr().is_ok(),
            "dispatcher_finalization_transport",
        )?;
        self.finalization = Some(super::resource_join::FinalizationSender::authenticated(
            stream, binding, self,
        )?);
        Ok(())
    }
    #[cfg(test)]
    fn adopt_directory_transfer(
        &mut self,
        binding: crate::coordination::native::DirectoryTransfer,
        pending: PendingDirectorySlots,
    ) -> Result<()> {
        drop(self.gate.lock_open()?);
        require(
            !self.directory_taken
                && self.directory.is_none()
                && Instant::now() < self.bootstrap_deadline,
            "team_controller_directory_bootstrap",
        )?;
        // Only this sealed context may assume ownership of reserved slots. An
        // unauthenticated/manual attempt never closes someone else's descriptors;
        // an inert isolated child that fails auth exits and the OS closes its copies.
        let slots = ReceivedDirectorySlots(Some(pending.0));
        slots.protect()?;
        self.directory = Some((binding, slots));
        Ok(())
    }
    #[cfg(test)]
    pub(crate) fn take_directory_transfer(
        &mut self,
        root: &std::path::Path,
        workspace: &crate::native_delivery::wire::Workspace,
        authority: &str,
        budget: &crate::coordination::native::EffectBudget,
    ) -> Result<Option<(crate::coordination::native::DirectoryTransfer, File, File)>> {
        drop(self.gate.lock_open()?);
        require(
            Instant::now() < self.bootstrap_deadline
                && !self.bootstrap_stop.load(Ordering::Acquire)
                && !self.directory_taken
                && budget.same_unit(self.bootstrap_deadline, &self.bootstrap_stop)
                && self.directory_scope.0 == root
                && &self.directory_scope.1 == workspace
                && self.directory_scope.2 == authority,
            "team_controller_directory_bootstrap",
        )?;
        self.directory_taken = true;
        if let Some(files) = self.owned_directory.take() {
            return Ok(Some(files));
        }
        let Some((binding, slots)) = self.directory.take() else {
            return Ok(None);
        };
        let (parent, journal) = slots.into_files(self)?;
        Ok(Some((binding, parent, journal)))
    }
    #[cfg(test)]
    pub(super) fn attach_directory(
        &mut self,
        engine: &mut crate::coordination::native::NativeCoordination,
    ) -> Result<()> {
        require(!self.directory_taken, "team_controller_directory_bootstrap")?;
        if self.directory.is_none() {
            self.directory_taken = true;
            return Ok(());
        }
        let budget = crate::coordination::native::EffectBudget::new(
            self.bootstrap_deadline,
            self.bootstrap_stop.clone(),
        )?;
        engine.attach_bootstrap_directory(self, &budget)
    }
    #[cfg(test)]
    pub(super) fn probe_directory_handoff(
        &mut self,
        engine: &mut crate::coordination::native::NativeCoordination,
        fault: u64,
        root: &std::path::Path,
    ) -> Result<()> {
        use crate::coordination::native::{EffectBudget, controlled_directory_fds};
        use std::os::fd::IntoRawFd;
        assert!(self.checkpoint.owner_ref.is_some());
        assert!(self.directory.is_some() && !self.directory_taken);
        assert!(controlled_directory_fds(engine).is_none());
        // The original parent must witness the actual child and retained batch
        // lock before this probe can finish, just as in the operator-only trials.
        let observed = Instant::now() + Duration::from_millis(250);
        while !root.join("normal-parent-observed-active").exists() {
            require(
                Instant::now() < observed.min(self.bootstrap_deadline),
                "controlled_parent_not_observed",
            )?;
            std::thread::sleep(Duration::from_millis(1));
        }
        let budget = EffectBudget::new(self.bootstrap_deadline, self.bootstrap_stop.clone())?;
        budget.check()?;
        let (scope_root, workspace, authority) = self.directory_scope.clone();
        let mut witness = serde_json::json!({"fault":fault,"authenticated_owner":self.checkpoint.owner_ref.clone(),
            "original_budget_constructed":true,"same_original_unit":budget.same_unit(self.bootstrap_deadline, &self.bootstrap_stop)});
        match fault {
            126 => {
                let other_stop = Arc::new(AtomicBool::new(false));
                let wrong = EffectBudget::new(self.bootstrap_deadline, other_stop)?;
                wrong.check()?;
                assert_eq!(wrong.absolute_deadline(), budget.absolute_deadline());
                assert!(!wrong.same_unit(self.bootstrap_deadline, &self.bootstrap_stop));
                let error = self
                    .take_directory_transfer(&scope_root, &workspace, &authority, &wrong)
                    .err()
                    .expect("wrong stop must refuse inside handoff");
                assert_eq!(error.code(), "team_controller_directory_bootstrap");
                budget.check()?; // Refusal cannot be credited to an expired original unit.
                assert!(!self.directory_taken && self.directory.is_some());
                witness["wrong_budget_constructed"] = serde_json::json!(true);
                witness["original_live_after_refusal"] = serde_json::json!(true);
                witness["handoff_error"] = serde_json::json!(error.code());
            }
            127 | 128 => {
                if fault == 127 {
                    let remaining = self
                        .bootstrap_deadline
                        .saturating_duration_since(Instant::now());
                    assert!(remaining <= Duration::from_secs(3));
                    std::thread::sleep(remaining + Duration::from_millis(1));
                    assert!(Instant::now() >= self.bootstrap_deadline);
                } else {
                    self.bootstrap_stop.store(true, Ordering::Release);
                }
                assert_eq!(
                    budget.check().unwrap_err().code(),
                    "controller_effect_budget"
                );
                // The budget was successfully constructed while live. Exercise
                // the actual handoff check, not a replacement-budget constructor.
                let error = self
                    .take_directory_transfer(&scope_root, &workspace, &authority, &budget)
                    .err()
                    .expect("invalid original unit must refuse handoff");
                assert_eq!(error.code(), "team_controller_directory_bootstrap");
                assert!(!self.directory_taken && self.directory.is_some());
                witness["original_unit_invalid"] = serde_json::json!(true);
                witness["handoff_error"] = serde_json::json!(error.code());
            }
            129 => {
                self.attach_directory(engine)?;
                let first = controlled_directory_fds(engine).expect("first actual cap must attach");
                let error = self
                    .take_directory_transfer(&scope_root, &workspace, &authority, &budget)
                    .err()
                    .expect("take cannot duplicate an already consumed transfer");
                assert_eq!(error.code(), "team_controller_directory_bootstrap");
                assert_eq!(
                    self.attach_directory(engine).unwrap_err().code(),
                    "team_controller_directory_bootstrap"
                );
                assert_eq!(controlled_directory_fds(engine), Some(first));
                budget.check()?;
                witness["first_cap_attached"] = serde_json::json!(true);
                witness["second_take_refused"] = serde_json::json!(true);
                witness["second_attachment_refused"] = serde_json::json!(true);
                witness["same_owned_fd_pair"] = serde_json::json!(true);
            }
            130 | 131 => {
                // Fault only the received, authenticated child's OWN custody.
                // No parent-global dup2 and no unowned FD number is closed.
                let (binding, slots) = self.directory.take().unwrap();
                let (parent, journal) = slots.into_files(self)?;
                if fault == 130 {
                    let received = [journal.into_raw_fd(), parent.into_raw_fd()];
                    self.directory = Some((binding, ReceivedDirectorySlots(Some(received))));
                    let error = self.attach_directory(engine).unwrap_err();
                    assert_eq!(error.code(), "native_journal_directory_changed");
                    for fd in received {
                        let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
                        assert!(
                            flags < 0
                                && std::io::Error::last_os_error().raw_os_error()
                                    == Some(libc::EBADF)
                        );
                    }
                    witness["handoff_error"] = serde_json::json!(error.code());
                } else {
                    drop(journal);
                    let parent_fd = parent.into_raw_fd();
                    // Re-enter the existing authenticated adoption check with a
                    // missing owned endpoint. It rejects before from_raw_fd.
                    let error = self
                        .adopt_directory_transfer(binding, PendingDirectorySlots([parent_fd, -1]))
                        .unwrap_err();
                    assert_eq!(error.code(), "team_controller_directory_transport");
                    let flags = unsafe { libc::fcntl(parent_fd, libc::F_GETFD) };
                    assert!(
                        flags < 0
                            && std::io::Error::last_os_error().raw_os_error() == Some(libc::EBADF)
                    );
                    witness["adoption_error"] = serde_json::json!(error.code());
                }
                witness["owned_received_fds_closed"] = serde_json::json!(true);
                assert!(controlled_directory_fds(engine).is_none());
            }
            132 => {
                let mut other_workspace = workspace.clone();
                other_workspace.epoch_id = if workspace.epoch_id == "f".repeat(32) {
                    "e".repeat(32)
                } else {
                    "f".repeat(32)
                };
                for (r, w, a) in [
                    (
                        scope_root.join("foreign-scope"),
                        workspace.clone(),
                        authority.clone(),
                    ),
                    (scope_root.clone(), other_workspace, authority.clone()),
                    (
                        scope_root.clone(),
                        workspace.clone(),
                        format!("{authority}-foreign"),
                    ),
                ] {
                    let error = self
                        .take_directory_transfer(&r, &w, &a, &budget)
                        .err()
                        .expect("foreign transfer scope must refuse");
                    assert_eq!(error.code(), "team_controller_directory_bootstrap");
                    assert!(!self.directory_taken && self.directory.is_some());
                }
                // Corrupt the actual received metadata only after original
                // Owner/digest authentication; do not manufacture a grant DTO.
                self.directory
                    .as_mut()
                    .unwrap()
                    .0
                    .controlled_mismatch_authority();
                let error = self.attach_directory(engine).unwrap_err();
                assert_eq!(error.code(), "native_journal_directory_scope");
                assert!(self.directory_taken && self.directory.is_none());
                assert!(controlled_directory_fds(engine).is_none());
                witness["root_workspace_authority_refused"] = serde_json::json!(true);
                witness["handoff_error"] = serde_json::json!(error.code());
            }
            _ => unreachable!(),
        }
        let attached = controlled_directory_fds(engine).is_some();
        assert_eq!(attached, fault == 129);
        witness["cap_attached"] = serde_json::json!(attached);
        std::fs::write(root.join("directory-handoff-probe.json"), encode(&witness)?)?;
        Ok(())
    }
    #[cfg(test)]
    pub(super) fn probe_directory_exec(&self, root: &std::path::Path) -> Result<()> {
        let mut child = Command::new("/proc/self/exe")
            .args([
                "--exact",
                "team_controller::host::directory_exec_probe_entry",
                "--nocapture",
                "--test-threads=1",
            ])
            .env_clear()
            .env("COVEN_DIRECTORY_EXEC_PROBE", "1")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .spawn()?;
        let result = (|| -> Result<()> {
            loop {
                if Instant::now() >= self.bootstrap_deadline
                    || self.bootstrap_stop.load(Ordering::Acquire)
                {
                    return Err(crate::Error("team_controller_deadline"));
                }
                if let Some(status) = child.try_wait()? {
                    return require(status.success(), "team_controller_directory_exec_leak");
                }
                std::thread::sleep(Duration::from_millis(1));
            }
        })();
        if result.is_err() {
            let _ = child.kill();
            let _ = child.wait();
        }
        result?;
        std::fs::write(
            root.join("directory-exec-probe"),
            b"actual original-child exec did not inherit reserved resources",
        )?;
        require(
            Instant::now() < self.bootstrap_deadline,
            "team_controller_deadline",
        )
    }
    pub(super) fn into_parts(self) -> (File, Handle, Checkpoint, Instant, ExecutionGate) {
        (
            self.lock,
            self.handle,
            self.checkpoint,
            self.deadline,
            self.gate,
        )
    }
}

pub(super) fn run_owned(journal: Journal, plan: Plan, ipc: UnixStream) -> Result<()> {
    run_owned_with(journal, plan, ipc, |_, _, context, mut ipc| {
        let (_lock, _, _, deadline, gate) = context.into_parts();
        let mut byte = [0];
        loop {
            if Instant::now() >= deadline {
                gate.close();
                return Err(crate::Error("team_controller_deadline"));
            }
            match ipc.read(&mut byte) {
                Ok(_) => {
                    gate.close();
                    return Ok(());
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(10))
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(e) => {
                    gate.close();
                    return Err(e.into());
                }
            }
        }
    })
}

pub(super) fn run_owned_with<T>(
    journal: Journal,
    plan: Plan,
    ipc: UnixStream,
    program: impl FnOnce(&Journal, &Plan, OwnedHostContext, UnixStream) -> Result<T>,
) -> Result<T> {
    let unit = ControlUnit::new(Instant::now() + Duration::from_secs(3), SharedStop::new())?;
    run_owned_with_unit(journal, plan, ipc, unit, program)
}
pub(super) fn run_owned_with_unit<T>(
    journal: Journal,
    plan: Plan,
    ipc: UnixStream,
    unit: ControlUnit,
    program: impl FnOnce(&Journal, &Plan, OwnedHostContext, UnixStream) -> Result<T>,
) -> Result<T> {
    run_owned_with_resources(
        journal,
        plan,
        ipc,
        unit,
        #[cfg(test)]
        None,
        program,
    )
}
#[cfg(test)]
pub(super) fn run_owned_with_directory_files<T>(
    journal: Journal,
    plan: Plan,
    ipc: UnixStream,
    unit: ControlUnit,
    directory: (crate::coordination::native::DirectoryTransfer, File, File),
    program: impl FnOnce(&Journal, &Plan, OwnedHostContext, UnixStream) -> Result<T>,
) -> Result<T> {
    run_owned_with_resources(journal, plan, ipc, unit, Some(directory), program)
}
fn run_owned_with_resources<T>(
    journal: Journal,
    plan: Plan,
    mut ipc: UnixStream,
    unit: ControlUnit,
    #[cfg(test)] owned_directory: Option<(
        crate::coordination::native::DirectoryTransfer,
        File,
        File,
    )>,
    program: impl FnOnce(&Journal, &Plan, OwnedHostContext, UnixStream) -> Result<T>,
) -> Result<T> {
    #[cfg(test)]
    let directory_files = if owned_directory.is_none() {
        receive_directory_files()?
    } else {
        None
    };
    private_control(&ipc)?;
    ipc.set_nonblocking(true)?;
    let lock = if std::env::var_os("COVEN_T_DISPATCH_BATCH_FD").is_some() {
        journal.inherited_dispatcher_batch_lock()?
    } else {
        journal.batch_lock()?
    };
    let bytes = receive(&mut ipc, START_BINDING_LIMIT, &unit)?;
    let binding: StartBinding = serde_json::from_value(n::parse_json(&bytes)?)?;
    require(
        binding.plan_ref == reference(Domain::Plan, &plan)?,
        "team_controller_binding",
    )?;
    require(
        binding.batch_transfer == std::env::var_os("COVEN_T_DISPATCH_BATCH_FD").is_some(),
        "dispatcher_batch_transport",
    )?;
    let now = monotonic_ms()?;
    require(
        binding.deadline_monotonic_ms > now
            && binding.deadline_monotonic_ms <= now.saturating_add(plan.limits.batch_ms).min(SAFE),
        "team_controller_deadline",
    )?;
    let deadline = Instant::now() + Duration::from_millis(binding.deadline_monotonic_ms - now);
    let guard = unit.guard(journal.root())?;
    let h = journal.load_with_unit(&guard, &unit)?;
    let e = h
        .entries
        .get(&binding.request_id)
        .ok_or(crate::Error("team_controller_binding"))?;
    let record = e.stage.record.as_ref().unwrap();
    require(
        e.confirmed
            && record.checkpoint.handle_ref.as_ref() == Some(&binding.handle_ref)
            && record.claim.as_ref().is_some_and(|c| {
                c.kind == ClaimKind::Start && c.secret_sha256 == n::raw_sha256(&binding.secret)
            }),
        "team_controller_binding",
    )?;
    let handle = record
        .handle
        .clone()
        .ok_or(crate::Error("team_controller_binding"))?;
    let start_claim = reference(
        Domain::Claim,
        record
            .claim
            .as_ref()
            .ok_or(crate::Error("dispatcher_start_claim"))?,
    )?;
    drop(guard);
    send(
        &mut ipc,
        format!("ready:{}\n", n::raw_sha256(&bytes)).as_bytes(),
        &unit,
    )?;
    let mut latch = [0];
    loop {
        unit.check()?;
        match ipc.read(&mut latch) {
            Ok(1) => break,
            Ok(_) => return Err(crate::Error("team_controller_stopped")),
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => unit.pause()?,
            Err(e) => return Err(e.into()),
        }
    }
    require(latch[0] == b'R', "team_controller_stopped")?;
    // Independently verify Owner confirmation inside the inert child too.
    let guard = unit.guard(journal.root())?;
    let h = journal.load_with_unit(&guard, &unit)?;
    let checkpoint = h
        .latest
        .ok_or(crate::Error("team_controller_owner_unavailable"))?;
    require(
        checkpoint.handle_ref.as_ref() == Some(&binding.handle_ref)
            && checkpoint.owner_ref.is_some()
            && !checkpoint.stop_requested,
        "team_controller_owner_unavailable",
    )?;
    #[cfg(test)]
    if binding.directory.is_some() || binding.finalization.is_some() || binding.delegation.is_some()
    {
        require(
            h.entries
                .values()
                .filter_map(|e| e.stage.record.as_ref())
                .filter_map(|r| r.owner.as_ref())
                .any(|owner| {
                    reference(Domain::Owner, owner).ok().as_ref() == checkpoint.owner_ref.as_ref()
                        && owner.ready_binding_sha256 == n::raw_sha256(&bytes)
                }),
            "team_controller_directory_bootstrap",
        )?;
    }
    #[cfg(test)]
    require(
        binding.directory.is_some() == (directory_files.is_some() || owned_directory.is_some()),
        "team_controller_directory_transport",
    )?;
    #[cfg(test)]
    require(
        binding.finalization.is_some() == std::env::var_os("COVEN_T_FINALIZATION_FD").is_some(),
        "dispatcher_finalization_transport",
    )?;
    if let Some(delegation) = &binding.delegation {
        require(
            delegation.root == journal.root()
                && delegation.plan == reference(Domain::Plan, &plan)?
                && delegation.workspace == plan.workspace_binding
                && delegation.authority == plan.coordination_authority_id
                && checkpoint.started_at_unix_ms >= delegation.from
                && checkpoint.started_at_unix_ms <= delegation.through,
            "dispatcher_delegation_scope",
        )?;
        delegation.validate_files_with_unit(&unit)?;
    }
    #[cfg(test)]
    if let Some((directory, _, _)) = &owned_directory {
        require(
            binding
                .directory
                .as_ref()
                .is_some_and(|selected| encode(selected).ok() == encode(directory).ok()),
            "selected_bootstrap_root",
        )?;
    }
    drop(guard);
    #[cfg(test)]
    std::fs::write(
        journal.root().join("foundation-released"),
        b"released after confirmed Owner",
    )?;
    send(&mut ipc, b"active\n", &unit)?;
    let gate = ExecutionGate::new();
    journal.bind_gate(gate.clone());
    let context = OwnedHostContext {
        #[cfg(test)]
        selected_binding: {
            use sha2::Digest;
            sha2::Sha256::digest(&bytes).into()
        },
        lock,
        handle,
        checkpoint,
        deadline,
        gate,
        finalization: None,
        start_claim,
        report_selection: plan.report_selection_ref.clone(),
        delegation: binding.delegation.clone(),
        #[cfg(test)]
        directory: None,
        #[cfg(test)]
        directory_taken: false,
        #[cfg(test)]
        owned_directory,
        #[cfg(test)]
        directory_scope: (
            journal.root().to_owned(),
            plan.workspace_binding.clone(),
            plan.coordination_authority_id.clone(),
        ),
        #[cfg(test)]
        bootstrap_deadline: unit.deadline(),
        #[cfg(test)]
        bootstrap_stop: unit.stop().flag(),
    };
    #[cfg(test)]
    let mut context = context;
    #[cfg(test)]
    if let Some(finalization) = binding.finalization.clone() {
        context.adopt_finalization(finalization)?;
    }
    #[cfg(test)]
    if let Some((binding, pending)) = binding.directory.clone().zip(directory_files) {
        context.adopt_directory_transfer(binding, pending)?;
    }
    program(&journal, &plan, context, ipc)
}

fn monotonic_ms() -> Result<u64> {
    let mut time = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: initialized writable timespec and the fixed system monotonic clock.
    require(
        unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut time) } == 0,
        "team_controller_clock",
    )?;
    let seconds = u64::try_from(time.tv_sec).map_err(|_| crate::Error("team_controller_clock"))?;
    let nanos = u64::try_from(time.tv_nsec).map_err(|_| crate::Error("team_controller_clock"))?;
    require(nanos < 1_000_000_000, "team_controller_clock")?;
    seconds
        .checked_mul(1000)
        .and_then(|v| v.checked_add(nanos / 1_000_000))
        .filter(|v| *v <= SAFE)
        .ok_or(crate::Error("team_controller_overflow"))
}

#[cfg(test)]
pub(super) fn controlled_entry_ipc() -> UnixStream {
    assert!(
        unsafe { libc::fcntl(CHILD_FD, libc::F_GETFD) } >= 0,
        "private owned IPC absent"
    );
    protect_resource_fds().expect("selected child resources must be close-on-exec");
    // SAFETY: only the isolated test bootstrap calls this, after its trusted
    // parent installed this private descriptor. Ownership transfers exactly once.
    let ipc = unsafe { UnixStream::from_raw_fd(CHILD_FD) };
    private_control(&ipc).expect("private child IPC must be close-on-exec");
    ipc
}

#[cfg(test)]
pub(crate) fn receive_selected_domain(
    root: &std::path::Path,
    workspace: crate::native_delivery::wire::Workspace,
    authority: &str,
    unit: &ControlUnit,
) -> Result<crate::coordination::native::bootstrap_transport::PendingSelection> {
    static TAKEN: AtomicBool = AtomicBool::new(false);
    require(
        !TAKEN.swap(true, Ordering::AcqRel),
        "selected_bootstrap_spent",
    )?;
    let borrowed = unsafe { std::os::fd::BorrowedFd::borrow_raw(CHILD_FD) };
    let stream = UnixStream::from(std::os::fd::OwnedFd::from(duplicate_resource(&borrowed)?));
    private_control(&stream)?;
    let root_fd =
        duplicate_resource(&unsafe { std::os::fd::BorrowedFd::borrow_raw(DIRECTORY_FDS[0]) })?;
    crate::coordination::native::bootstrap_transport::receive(
        &stream, root, workspace, authority, &root_fd, unit,
    )
}

#[cfg(test)]
#[test]
fn directory_exec_probe_entry() {
    if std::env::var_os("COVEN_DIRECTORY_EXEC_PROBE").is_none() {
        return;
    }
    for fd in [190, 191, 192, 193, 198, 199] {
        let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
        let error = std::io::Error::last_os_error();
        assert!(
            flags < 0 && error.raw_os_error() == Some(libc::EBADF),
            "resource descriptor leaked across exec: {fd}"
        );
    }
}
#[cfg(test)]
#[test]
fn dispatcher_spawn_error_guard_reaps_actual_child_before_return() {
    let child = Command::new("/proc/self/exe")
        .args([
            "--exact",
            "team_controller::host::dispatcher_spawn_guard_wait_entry",
            "--nocapture",
        ])
        .env("COVEN_QA_SPAWN_GUARD", "1")
        .spawn()
        .unwrap();
    let pid = child.id() as libc::pid_t;
    let result = (|| -> Result<()> {
        let _owned = SpawnedChild(Some(child));
        Err(crate::Error("controlled_after_spawn_failure"))
    })();
    assert_eq!(result.unwrap_err().code(), "controlled_after_spawn_failure");
    let mut status = 0;
    assert_eq!(
        unsafe { libc::waitpid(pid, &mut status, libc::WNOHANG) },
        -1
    );
    assert_eq!(
        std::io::Error::last_os_error().raw_os_error(),
        Some(libc::ECHILD)
    );
}
#[cfg(test)]
#[test]
fn dispatcher_spawn_guard_wait_entry() {
    if std::env::var_os("COVEN_QA_SPAWN_GUARD").is_some() {
        std::thread::sleep(Duration::from_secs(30));
    }
}

#[cfg(test)]
#[test]
fn directory_partial_transport_closes_only_owned_duplicates_and_preserves_foreign_source() {
    let source = File::open("/proc/self/exe").unwrap();
    use std::os::fd::IntoRawFd;
    let owned = duplicate_resource(&source).unwrap().into_raw_fd();
    let slots = ReceivedDirectorySlots(Some([owned, -1]));
    assert!(slots.protect().is_err());
    drop(slots);
    let flags = unsafe { libc::fcntl(owned, libc::F_GETFD) };
    assert!(flags < 0 && std::io::Error::last_os_error().raw_os_error() == Some(libc::EBADF));
    assert!(
        source.metadata().unwrap().is_file(),
        "foreign original source is not owned by the transport guard"
    );
}

#[cfg(test)]
pub(super) fn start_before_owner(
    selection: &TrustedRunSelection,
    request: Request,
    io: &impl OwnershipLogIo,
    hook: impl FnOnce(&ExecutionGate) -> Result<()>,
) -> Result<(MutationResult, Option<OwnedHost>)> {
    start_with(selection, request, io, hook)
}

#[cfg(test)]
pub(super) fn wait_active(host: &mut OwnedHost) -> Result<()> {
    let unit = ControlUnit::new(Instant::now() + Duration::from_secs(1), SharedStop::new())?;
    require(
        receive(host.ipc.as_mut().unwrap(), 128, &unit)? == b"active",
        "team_controller_readiness",
    )
}

#[cfg(test)]
pub(super) fn poll_operator_advisory(host: &mut OwnedHost) -> Result<Option<String>> {
    let ipc = host
        .ipc
        .as_mut()
        .ok_or(crate::Error("team_controller_ipc"))?;
    let mut byte = [0];
    // SAFETY: one writable byte, live owned nonblocking socket; no fd transfer.
    let count = unsafe { libc::recv(ipc.as_raw_fd(), byte.as_mut_ptr().cast(), 1, libc::MSG_PEEK) };
    let peek = if count < 0 {
        Err(std::io::Error::last_os_error())
    } else {
        Ok(count as usize)
    };
    match peek {
        Ok(0) => Ok(None),
        Ok(_) => {
            let unit =
                ControlUnit::new(Instant::now() + Duration::from_secs(1), SharedStop::new())?;
            let message = receive(ipc, 128, &unit)?;
            let digest = message
                .strip_prefix(b"needs-operator:")
                .ok_or(crate::Error("team_controller_ipc"))?;
            let digest =
                std::str::from_utf8(digest).map_err(|_| crate::Error("team_controller_ipc"))?;
            require(digest.len() == 64, "team_controller_ipc")?;
            Ok(Some(digest.into()))
        }
        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => Ok(None),
        Err(e) => Err(e.into()),
    }
}
#[cfg(test)]
pub(super) fn send_operator_frame(host: &mut OwnedHost, frame: &[u8]) -> Result<()> {
    let unit = ControlUnit::new(
        Instant::now() + Duration::from_secs(1),
        host.gate.stop_flag().clone(),
    )?;
    send(
        host.ipc
            .as_mut()
            .ok_or(crate::Error("team_controller_ipc"))?,
        frame,
        &unit,
    )
}
