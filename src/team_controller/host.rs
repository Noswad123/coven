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
}
impl StopMonitor {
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
}
pub(super) struct DispatchLease(Arc<Mutex<usize>>);
impl Drop for DispatchLease {
    fn drop(&mut self) {
        *self.0.lock().unwrap_or_else(|e| e.into_inner()) -= 1;
    }
}
impl ExecutionGate {
    pub(super) fn same(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.open, &other.open)
    }
    pub(super) fn new() -> Self {
        Self {
            open: Arc::new(Mutex::new(true)),
            stop: SharedStop::new(),
            dispatch: Arc::new(Mutex::new(0)),
        }
    }
    pub(super) fn close(&self) {
        let mut open = self.open.lock().unwrap_or_else(|e| e.into_inner());
        *open = false;
        self.stop.close();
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
pub(super) struct TrustedRunSelection {
    pub journal: Journal,
    pub plan: Plan,
    executable: File,
    executable_identity: (u64, u64, u64, std::time::SystemTime),
    executable_ref: ExactRef,
    clock: Clock,
    #[cfg(test)]
    fixture_inventory: std::path::PathBuf,
    #[cfg(test)]
    fixture_lineage: Option<std::path::PathBuf>,
    #[cfg(test)]
    fixture_native: bool,
}
impl TrustedRunSelection {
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
            fixture_inventory: inventory,
            fixture_lineage: None,
            fixture_native: false,
        })
    }
    #[cfg(test)]
    pub(super) fn with_lineage_source(mut self, source: std::path::PathBuf) -> Self {
        self.fixture_lineage = Some(source);
        self
    }
    #[cfg(test)]
    pub(super) fn with_native_program(mut self) -> Self {
        self.fixture_native = true;
        self
    }
    fn command(&self, _child_ipc: &UnixStream) -> Result<Command> {
        let m = self.executable.metadata()?;
        require(
            m.is_file()
                && m.nlink() == 1
                && (m.dev(), m.ino(), m.len(), m.modified()?) == self.executable_identity,
            "team_controller_executable",
        )?;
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
        }
        #[cfg(not(test))]
        {
            Err(crate::Error("team_controller_host_unenrolled"))
        }
        #[cfg(test)]
        {
            let fd = _child_ipc.as_raw_fd();
            // SAFETY: pre_exec performs only async-signal-safe descriptor syscalls.
            // The owned IPC endpoint stays alive through spawn; no global fd state.
            unsafe {
                cmd.pre_exec(move || {
                    if libc::dup2(fd, CHILD_FD) < 0 || libc::fcntl(CHILD_FD, libc::F_SETFD, 0) < 0 {
                        return Err(std::io::Error::last_os_error());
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
}
/// Live-only external Host binding. Its opaque Ref resolves only through this
/// owned scope, never through a serialized Owner or an executable/PID lookup.
struct HostBinding {
    reference: ExactRef,
    executable_ref: ExactRef,
    executable_identity: (u64, u64, u64, std::time::SystemTime),
    ipc_fd: i32,
}
impl OwnedHost {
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
            let _ = ipc.shutdown(std::net::Shutdown::Both);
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
            if child.try_wait()?.is_some() {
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
    let (child, mut bytes) = spawn_once(
        selection,
        &child_ipc,
        permit,
        decision.receipt.request_id.clone(),
        deadline_monotonic_ms,
        &unit,
    )?;
    #[cfg(test)]
    trace("spawned");
    drop(child_ipc);
    let mut owned = OwnedHost {
        child: Some(child),
        ipc: None,
        gate: gate.clone(),
        handle: handle.clone(),
        released: false,
        binding: scope_binding,
        owner_ref: None,
        deadline_monotonic_ms,
        last_wall: owner_record.request.at_unix_ms,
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
) -> Result<(Child, Vec<u8>)> {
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
    };
    let mut bytes = encode(&binding)?;
    require(bytes.len() <= 4096, "team_controller_schema")?;
    let mut command = selection.command(ipc)?;
    unit.check()?;
    // Move-only permit is consumed by this exact one-invocation gateway, even
    // when spawning fails. The child remains inert until Owner confirmation.
    let child = match command.spawn() {
        Ok(child) => child,
        Err(error) => {
            bytes.fill(0);
            return Err(error.into());
        }
    };
    Ok((child, bytes))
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
pub(super) struct OwnedHostContext {
    lock: File,
    handle: Handle,
    checkpoint: Checkpoint,
    deadline: Instant,
    gate: ExecutionGate,
}
impl OwnedHostContext {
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

pub(super) fn run_owned_with(
    journal: Journal,
    plan: Plan,
    mut ipc: UnixStream,
    program: impl FnOnce(&Journal, &Plan, OwnedHostContext, UnixStream) -> Result<()>,
) -> Result<()> {
    private_control(&ipc)?;
    ipc.set_nonblocking(true)?;
    let unit = ControlUnit::new(Instant::now() + Duration::from_secs(3), SharedStop::new())?;
    let lock = journal.batch_lock()?;
    let bytes = receive(&mut ipc, 4096, &unit)?;
    let binding: StartBinding = serde_json::from_value(n::parse_json(&bytes)?)?;
    require(
        binding.plan_ref == reference(Domain::Plan, &plan)?,
        "team_controller_binding",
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
    drop(guard);
    #[cfg(test)]
    std::fs::write(
        journal.root().join("foundation-released"),
        b"released after confirmed Owner",
    )?;
    send(&mut ipc, b"active\n", &unit)?;
    let gate = ExecutionGate::new();
    journal.bind_gate(gate.clone());
    program(
        &journal,
        &plan,
        OwnedHostContext {
            lock,
            handle,
            checkpoint,
            deadline,
            gate,
        },
        ipc,
    )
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
    // SAFETY: only the isolated test bootstrap calls this, after its trusted
    // parent installed this private descriptor. Ownership transfers exactly once.
    let ipc = unsafe { UnixStream::from_raw_fd(CHILD_FD) };
    private_control(&ipc).expect("private child IPC must be close-on-exec");
    ipc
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
