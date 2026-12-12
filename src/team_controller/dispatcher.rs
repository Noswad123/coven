//! Private selected-Host FIFO. Intents are NOT Runs or native capacity grants.
use super::{
    fence_store::{FenceBinding, FenceStore, SelectedDomain},
    host::{ExecutionGate, OwnedHost, TrustedRunSelection},
    resource_join::{ClosedOwnedScope, FinalizationBinding},
    *,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::VecDeque,
    fs,
    os::{
        fd::AsRawFd,
        unix::{fs::MetadataExt, net::UnixStream},
    },
    path::{Path, PathBuf},
    rc::Rc,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU8, Ordering},
    },
    time::Instant,
};
const ORIGINAL_INPUTS: [&str; 30] = [
    "normal-semantic-approvals.json",
    "normal-builds.json",
    "selected-normal-plan.json",
    "flow-plans.json",
    "normal-operator.json",
    "runtime-a.json",
    "runtime-b.json",
    "runtime-c.json",
    "runtime-d.json",
    "a/a",
    "a/b",
    "a/c",
    "b/a",
    "b/b",
    "b/c",
    "c/a",
    "c/b",
    "c/c",
    "d/a",
    "d/b",
    "d/c",
    "d/e",
    "d/f",
    "djinn-a",
    "djinn-b",
    "djinn-c",
    "djinn-d",
    "owned-inventory-evidence/catalog.json",
    "queued-t-inventory/catalog", // Logical input key; tests bind the selected external catalog.
    "coven.json",
];
const OPTIONAL_INPUTS: [&str; 2] = [
    "normal-current-plan.json",
    "normal-replacement-runtime.json",
];

pub(crate) struct CancelPort {
    cancelled: AtomicBool,
    state: Mutex<(Option<ExecutionGate>, Option<UnixStream>)>,
}
#[cfg(test)]
pub(crate) fn qa_root() -> Result<PathBuf> {
    let path = PathBuf::from(
        std::env::var_os("TMPDIR").ok_or(crate::Error("dispatcher_qa_tmpdir_required"))?,
    );
    let root = fs::canonicalize(&path)?;
    let cache = std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").unwrap()).join(".cache"));
    let parent = fs::canonicalize(cache.join("agent-test-runs"))?;
    require(
        root.starts_with(&parent) && root != parent,
        "dispatcher_qa_owned_run_required",
    )?;
    let metadata = fs::symlink_metadata(&root)?;
    require(
        metadata.is_dir()
            && metadata.uid() == unsafe { libc::geteuid() }
            && metadata.mode() & 0o7777 == 0o700,
        "dispatcher_qa_private_run_required",
    )?;
    #[cfg(target_os = "linux")]
    {
        let name = std::ffi::CString::new(root.as_os_str().as_encoded_bytes())
            .map_err(|_| crate::Error("dispatcher_qa_tmpdir"))?;
        let mut stat = std::mem::MaybeUninit::<libc::statfs>::uninit();
        require(
            unsafe { libc::statfs(name.as_ptr(), stat.as_mut_ptr()) } == 0,
            "dispatcher_qa_tmpdir",
        )?;
        let kind = unsafe { stat.assume_init() }.f_type as u64 & 0xffff_ffff;
        require(
            !matches!(kind, 0x01021994 | 0x858458f6),
            "dispatcher_qa_disk_required",
        )?;
    }
    Ok(root)
}
impl CancelPort {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            cancelled: AtomicBool::new(false),
            state: Mutex::new((None, None)),
        })
    }
    pub(crate) fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(gate) = &state.0 {
            gate.close();
        }
        if let Some(ipc) = &state.1 {
            let _ = ipc.shutdown(std::net::Shutdown::Both);
        }
    }
    pub(super) fn bind_gate(&self, gate: &ExecutionGate) -> Result<()> {
        let mut state = self
            .state
            .lock()
            .map_err(|_| crate::Error("dispatcher_cancel_port"))?;
        require(state.0.is_none(), "dispatcher_cancel_port_reused")?;
        state.0 = Some(gate.clone());
        if self.cancelled() {
            gate.close();
        }
        Ok(())
    }
    pub(super) fn bind_ipc(&self, ipc: &UnixStream) -> Result<()> {
        let copy = ipc.try_clone()?;
        let flags = unsafe { libc::fcntl(copy.as_raw_fd(), libc::F_GETFD) };
        require(
            flags >= 0
                && unsafe {
                    libc::fcntl(copy.as_raw_fd(), libc::F_SETFD, flags | libc::FD_CLOEXEC)
                } >= 0,
            "dispatcher_cancel_port",
        )?;
        let mut state = self
            .state
            .lock()
            .map_err(|_| crate::Error("dispatcher_cancel_port"))?;
        require(state.1.is_none(), "dispatcher_cancel_port_reused")?;
        state.1 = Some(copy);
        if self.cancelled() {
            if let Some(gate) = &state.0 {
                gate.close();
            }
            let _ = ipc.shutdown(std::net::Shutdown::Both);
        }
        Ok(())
    }
    pub(super) fn cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }
}
/// Opaque cancellation-only ticket. No path, PID, permission or recovered owner.
pub(crate) struct OwnerTicket {
    port: Arc<CancelPort>,
    state: Arc<AtomicU8>,
    timings: Arc<Mutex<QueueTimings>>,
}
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct QueueTimings {
    #[cfg(test)]
    pub activated_at: Option<Instant>,
    pub enqueue_to_activation_us: Option<u64>,
    pub activation_to_handle_us: Option<u64>,
    pub activation_to_settled_us: Option<u64>,
}
impl OwnerTicket {
    pub(crate) fn cancel(&self) {
        self.port.cancel();
    }
    pub(crate) fn state(&self) -> TicketState {
        match self.state.load(Ordering::Acquire) {
            0 => TicketState::Pending,
            1 => TicketState::Starting,
            2 => TicketState::Active,
            3 => TicketState::Quiescing,
            4 => TicketState::Unknown,
            5 => TicketState::Finished,
            _ => TicketState::Cancelled,
        }
    }
    pub(crate) fn timings(&self) -> QueueTimings {
        *self.timings.lock().unwrap_or_else(|e| e.into_inner())
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TicketState {
    Pending,
    Starting,
    Active,
    Quiescing,
    Unknown,
    Finished,
    Cancelled,
}
struct EnrollmentOwner {
    port: Arc<CancelPort>,
    issuer: Option<Rc<crate::coordination::native::ControllerSelectionRevocation>>,
}
impl Drop for EnrollmentOwner {
    fn drop(&mut self) {
        self.port.cancel();
    }
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Delegation {
    pub version: u8,
    pub selection: ExactRef,
    pub plan: ExactRef,
    pub root: PathBuf,
    pub workspace: n::wire::Workspace,
    pub authority: String,
    pub from: u64,
    pub through: u64,
    pub epoch: String,
    pub files: Vec<(String, String, u64, u64)>,
    pub absent: Vec<String>,
    #[cfg(test)]
    pub inventory: PathBuf,
}
/// Lifetime owner is retained in pending/active custody; dropping it revokes the
/// original run even when cancellation-ticket socket clones remain elsewhere.
pub(crate) struct OriginalQueuedEnrollment {
    binding: Delegation,
    _owner: EnrollmentOwner,
    submitted: Instant,
    port: Arc<CancelPort>,
}
impl OriginalQueuedEnrollment {
    #[cfg(test)]
    pub(crate) fn observe_original_inputs(
        root: &Path,
        inventory: &Path,
        unit: &budget::ControlUnit,
    ) -> Result<()> {
        require(
            crate::read_fs::observed::active(),
            "dispatcher_original_capture_absent",
        )?;
        // Enrollment consumes planned immutable instructions too. The subsequent
        // actual restore reads into the SAME observation, never a later copy.
        for name in ORIGINAL_INPUTS {
            unit.check()?;
            let path = if name == "queued-t-inventory/catalog" {
                crate::read_fs::managed(inventory, Path::new("catalog"), false)?
            } else {
                crate::read_fs::managed(root, Path::new(name), false)?
            };
            crate::read_fs::read_regular(&path, 1024 * 1024)?;
        }
        for name in OPTIONAL_INPUTS {
            let optional = root.join(name);
            match fs::symlink_metadata(&optional) {
                Ok(_) => {
                    crate::read_fs::read_regular(&optional, 1024 * 1024)?;
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    crate::read_fs::observed::absent(&optional)?
                }
                Err(error) => return Err(error.into()),
            }
        }
        unit.check()
    }
    #[cfg(test)]
    pub(crate) fn controlled_capture(
        selection: &TrustedRunSelection,
        caller: &crate::coordination::native::TrustedCoordinationCaller,
        from: u64,
        through: u64,
        consumed: &crate::read_fs::observed::Observation,
        issuer: Rc<crate::coordination::native::ControllerSelectionRevocation>,
        unit: &budget::ControlUnit,
    ) -> Result<Self> {
        use crate::native_delivery::WireData;
        let submitted = unit
            .deadline()
            .checked_sub(std::time::Duration::from_secs(3))
            .ok_or(crate::Error("dispatcher_original_anchor"))?;
        require(
            from == 10 && through == 240010,
            "dispatcher_original_policy_interval",
        )?;
        unit.check()?;
        consumed.check()?;
        let guard = unit.guard(selection.journal.root())?;
        caller.controller_queue_scope(
            &guard,
            &selection.plan.workspace_binding,
            &selection.plan.coordination_authority_id,
        )?;
        let mut files = Vec::new();
        let inventory = selection.controlled_inventory();
        for name in ORIGINAL_INPUTS {
            unit.check()?;
            let path = if name == "queued-t-inventory/catalog" {
                inventory.join("catalog")
            } else {
                selection.journal.root().join(name)
            };
            let (hash, device, inode) = consumed.file_binding(&path)?;
            files.push((name.into(), hash, device, inode));
        }
        let mut absent = Vec::new();
        for optional in OPTIONAL_INPUTS {
            if consumed.was_absent(&selection.journal.root().join(optional)) {
                absent.push(optional.into());
            } else {
                let (hash, device, inode) =
                    consumed.file_binding(&selection.journal.root().join(optional))?;
                files.push((optional.into(), hash, device, inode));
            }
        }
        selection.plan.workspace_binding.validate()?;
        let plan = reference(Domain::Plan, &selection.plan)?;
        let epoch = n::raw_sha256(&super::host::random()?);
        let selection_ref = ExactRef {
            id: epoch.clone(),
            sha256: n::raw_sha256(&encode(&(
                plan.clone(),
                &files,
                &absent,
                from,
                through,
                inventory,
            ))?),
        };
        let port = CancelPort::new();
        let revoker = port.clone();
        issuer.couple_retirement(Arc::new(move || revoker.cancel()))?;
        unit.check()?;
        Ok(Self {
            binding: Delegation {
                version: 1,
                selection: selection_ref,
                plan,
                root: selection.journal.root().into(),
                workspace: selection.plan.workspace_binding.clone(),
                authority: selection.plan.coordination_authority_id.clone(),
                from,
                through,
                epoch,
                files,
                absent,
                inventory: inventory.into(),
            },
            _owner: EnrollmentOwner {
                port: port.clone(),
                issuer: Some(issuer),
            },
            port,
            submitted,
        })
    }
    pub(super) fn retire(&self) {
        self.port.cancel();
    }
    pub(crate) fn revoker(&self) -> Arc<CancelPort> {
        self.port.clone()
    }
    fn eligible(&self) -> Result<u64> {
        require(!self.port.cancelled(), "dispatcher_enrollment_revoked")?;
        require(
            self._owner
                .issuer
                .as_ref()
                .is_some_and(|issuer| issuer.live()),
            "dispatcher_original_issuer_retired",
        )?;
        let now = self
            .binding
            .from
            .checked_add(self.submitted.elapsed().as_millis() as u64)
            .filter(|n| *n <= SAFE)
            .ok_or(crate::Error("dispatcher_clock"))?;
        require(
            now <= self.binding.through,
            "dispatcher_enrollment_expired_or_changed",
        )?;
        Ok(now)
    }
    pub(super) fn validate(
        &self,
        selection: &TrustedRunSelection,
        unit: &budget::ControlUnit,
    ) -> Result<u64> {
        unit.check()?;
        let now = self.eligible()?;
        #[cfg(test)]
        require(
            self.binding.inventory == selection.controlled_inventory(),
            "dispatcher_original_inventory_changed",
        )?;
        self.binding.validate_files_with_unit(unit)?;
        require(
            self.binding.root == selection.journal.root()
                && self.binding.plan == reference(Domain::Plan, &selection.plan)?
                && self.binding.workspace == selection.plan.workspace_binding
                && self.binding.authority == selection.plan.coordination_authority_id,
            "dispatcher_enrollment_expired_or_changed",
        )?;
        unit.check()?;
        Ok(now)
    }
}
impl Delegation {
    fn input_path(&self, name: &str) -> Result<PathBuf> {
        #[cfg(test)]
        if name == "queued-t-inventory/catalog" {
            require(
                !self.inventory.starts_with(&self.root),
                "dispatcher_original_inventory_layout",
            )?;
            return crate::read_fs::managed(&self.inventory, Path::new("catalog"), false);
        }
        crate::read_fs::managed(&self.root, Path::new(name), false)
    }
    pub(crate) fn validate_consumed(
        &self,
        consumed: &crate::read_fs::observed::Observation,
        unit: &budget::ControlUnit,
    ) -> Result<()> {
        unit.check()?;
        for (name, hash, device, inode) in &self.files {
            require(
                consumed.file_binding(&self.input_path(name)?)? == (hash.clone(), *device, *inode),
                "dispatcher_restored_input_substitution",
            )?;
        }
        for name in &self.absent {
            require(
                consumed.was_absent(&self.root.join(name)),
                "dispatcher_restored_optional_substitution",
            )?;
        }
        consumed.check()?;
        unit.check()
    }
    pub(crate) fn validate_running_files(&self, unit: &budget::ControlUnit) -> Result<()> {
        self.validate_bound_files(unit, true)
    }
    pub(crate) fn validate_files(&self) -> Result<()> {
        self.validate_files_with_unit(&budget::ControlUnit::metadata()?)
    }
    pub(crate) fn validate_files_with_unit(&self, unit: &budget::ControlUnit) -> Result<()> {
        self.validate_bound_files(unit, false)
    }
    fn validate_bound_files(&self, unit: &budget::ControlUnit, running: bool) -> Result<()> {
        unit.check()?;
        use crate::native_delivery::WireData;
        self.plan.validate()?;
        self.selection.validate()?;
        self.workspace.validate()?;
        #[cfg(test)]
        let binding_hash = n::raw_sha256(&encode(&(
            self.plan.clone(),
            &self.files,
            &self.absent,
            self.from,
            self.through,
            &self.inventory,
        ))?);
        #[cfg(not(test))]
        let binding_hash = n::raw_sha256(&encode(&(
            self.plan.clone(),
            &self.files,
            &self.absent,
            self.from,
            self.through,
        ))?);
        require(
            self.version == 1
                && self.files.len() + self.absent.len()
                    == ORIGINAL_INPUTS.len() + OPTIONAL_INPUTS.len()
                && self
                    .absent
                    .iter()
                    .all(|name| OPTIONAL_INPUTS.contains(&name.as_str()))
                && self.absent.len() <= OPTIONAL_INPUTS.len()
                && self
                    .absent
                    .iter()
                    .enumerate()
                    .all(|(i, name)| !self.absent[..i].contains(name))
                && self
                    .absent
                    .iter()
                    .all(|name| self.files.iter().all(|file| &file.0 != name))
                && self
                    .files
                    .iter()
                    .enumerate()
                    .all(|(i, file)| self.files[..i].iter().all(|prior| prior.0 != file.0))
                && self.selection.id == self.epoch
                && self.selection.sha256 == binding_hash
                && self.from <= self.through
                && self.through <= SAFE,
            "dispatcher_delegation",
        )?;
        for (name, hash, device, inode) in &self.files {
            unit.check()?;
            if running
                && matches!(
                    name.as_str(),
                    "flow-plans.json"
                        | "runtime-a.json"
                        | "runtime-b.json"
                        | "runtime-c.json"
                        | "runtime-d.json"
                        | "owned-inventory-evidence/catalog.json"
                        | "queued-t-inventory/catalog"
                        | "coven.json"
                        | "normal-current-plan.json"
                )
            {
                continue;
            }
            require(
                ORIGINAL_INPUTS.contains(&name.as_str())
                    || OPTIONAL_INPUTS.contains(&name.as_str()),
                "dispatcher_delegation_file",
            )?;
            let path = unit.checked(|| self.input_path(name))?;
            let m = unit.checked(|| fs::symlink_metadata(&path))?;
            let bytes = unit.checked(|| crate::read_fs::read_regular(&path, 1024 * 1024))?;
            require(
                m.is_file()
                    && !m.file_type().is_symlink()
                    && m.dev() == *device
                    && m.ino() == *inode
                    && n::raw_sha256(&bytes) == *hash,
                "dispatcher_original_enrollment_changed",
            )?;
        }
        if !running {
            for name in &self.absent {
                unit.check()?;
                require(
                    fs::symlink_metadata(self.root.join(name))
                        .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound),
                    "dispatcher_original_optional_changed",
                )?;
            }
        }
        unit.check()
    }
}
/// Actual selected Host adapters must provide current INDEPENDENT metadata read
/// authority. No generic bool, saved budget or PID-derived recovery constructor.
pub(crate) trait SettlementSource {
    fn owner_lost(&mut self) {}
    fn resources_closed(&mut self, _proof: &ClosedOwnedScope) {}
    fn restore(
        &self,
        guard: &crate::storage::WorkspaceGuard,
        unit: &budget::ControlUnit,
    ) -> Result<crate::coordination::native::NativeCoordination>;
}
pub(crate) struct PreparedTeam {
    pub selection: TrustedRunSelection,
    pub enrollment: OriginalQueuedEnrollment,
    pub metadata: Box<dyn SettlementSource>,
}
impl PreparedTeam {
    pub(crate) fn workspace_root(&self) -> &Path {
        self.selection.journal.root()
    }
    #[cfg(test)]
    pub(crate) fn controlled_workspace_lock(&self) -> Result<std::fs::File> {
        self.selection.journal.batch_lock()
    }
}
struct Intent {
    team: PreparedTeam,
    state: Arc<AtomicU8>,
    enqueued: Instant,
    timings: Arc<Mutex<QueueTimings>>,
}
struct Running {
    team: PreparedTeam,
    state: Arc<AtomicU8>,
    fence: FenceBinding,
    host: Option<OwnedHost>,
    starting: Option<super::host::QueuedStart>,
    closed: Option<ClosedOwnedScope>,
    activated: Instant,
    timings: Arc<Mutex<QueueTimings>>,
    settlement_attempted: bool,
    closure_failed: bool,
    #[cfg(test)]
    operator_ready: bool,
    #[cfg(test)]
    failure: Option<&'static str>,
}
pub(crate) struct Dispatcher {
    store: FenceStore,
    pending: VecDeque<Intent>,
    running: [Option<Running>; 2],
    _single_thread: Rc<()>,
}
impl Dispatcher {
    /// Assertion data only. Neither a cloned closure token nor a clear permit.
    #[cfg(test)]
    pub(crate) fn controlled_slot_evidence(&self, slot: usize) -> serde_json::Value {
        let active = self.running[slot].as_ref();
        let closed = active.and_then(|active| active.closed.as_ref());
        serde_json::json!({
            "stored_fence":self.store.slots()[slot],
            "live_fence":active.map(|active| &active.fence),
            "closed":closed.map(ClosedOwnedScope::controlled_evidence),
            "closure_matches":closed.zip(self.store.slots()[slot].as_ref()).is_some_and(|(closed, fence)| closed.matches(self.store.domain(), slot, fence.generation, &fence.selection))
        })
    }
    #[cfg(test)]
    pub(crate) fn controlled_diagnostics(
        &self,
        slot: usize,
    ) -> (Option<bool>, Option<&'static str>) {
        self.running
            .get(slot)
            .and_then(Option::as_ref)
            .map_or((None, None), |active| {
                (
                    active
                        .host
                        .as_ref()
                        .and_then(OwnedHost::controlled_exit_success),
                    active.failure,
                )
            })
    }
    #[cfg(test)]
    pub(crate) fn controlled_linked_operator(
        &mut self,
        slot: usize,
        approved: &super::tests::normal::NormalSelection,
    ) -> Result<bool> {
        let active = self
            .running
            .get_mut(slot)
            .and_then(Option::as_mut)
            .ok_or(crate::Error("dispatcher_no_live_custody"))?;
        require(
            active.team.selection.journal.selected_plan_bounds() == approved.plans
                && active.team.selection.plan == approved.plans[0],
            "dispatcher_unapproved_operator_lineage",
        )?;
        let host = active
            .host
            .as_mut()
            .ok_or(crate::Error("dispatcher_owner_not_active"))?;
        if !active.operator_ready {
            super::host::wait_active(host)?;
            active.operator_ready = true;
        }
        let Some(checkpoint) = super::host::poll_operator_advisory(host)? else {
            return Ok(false);
        };
        let mut frame = vec![b'L'];
        frame.extend_from_slice(&1u64.to_be_bytes());
        for digest in [checkpoint, approved.commitment()] {
            for i in (0..64).step_by(2) {
                frame.push(
                    u8::from_str_radix(&digest[i..i + 2], 16)
                        .map_err(|_| crate::Error("dispatcher_operator_binding"))?,
                );
            }
        }
        super::host::send_operator_frame(host, &frame)?;
        Ok(true)
    }
    #[cfg(test)]
    pub(crate) fn controlled_retire_original(&self, slot: usize) {
        self.running[slot]
            .as_ref()
            .unwrap()
            .team
            .enrollment
            ._owner
            .issuer
            .as_ref()
            .unwrap()
            .invalidate();
    }
    #[cfg(test)]
    pub(crate) fn controlled_cut_reservation_budget(&mut self) {
        self.store.controlled_cut_reservation_budget();
    }
    #[cfg(test)]
    pub(crate) fn controlled_closed_custody(&self, slot: usize) -> bool {
        self.running[slot]
            .as_ref()
            .is_some_and(|active| active.closed.is_some())
    }
    #[cfg(test)]
    pub(crate) fn controlled_batch_is_held(&self, slot: usize) -> bool {
        self.running[slot]
            .as_ref()
            .unwrap()
            .team
            .selection
            .journal
            .batch_lock()
            .is_err()
    }
    #[cfg(test)]
    pub(crate) fn controlled_child_finalized(&self, slot: usize) -> bool {
        self.running[slot]
            .as_ref()
            .and_then(|active| active.host.as_ref())
            .is_some_and(|host| host.child_finalized())
    }
    #[cfg(test)]
    pub(crate) fn controlled_child_alive(&mut self, slot: usize) -> bool {
        self.running[slot]
            .as_mut()
            .and_then(|active| active.host.as_mut())
            .is_some_and(|host| host.is_active().unwrap())
    }
    #[cfg(test)]
    pub(crate) fn controlled_expire_pending(&mut self, index: usize) {
        self.pending[index].team.enrollment.submitted =
            Instant::now() - std::time::Duration::from_millis(240001);
    }
    pub(crate) fn open(selected: &SelectedDomain) -> Result<Self> {
        Ok(Self {
            store: selected.open()?,
            pending: VecDeque::with_capacity(8),
            running: [None, None],
            _single_thread: Rc::new(()),
        })
    }
    pub(crate) fn submit(&mut self, team: PreparedTeam) -> Result<OwnerTicket> {
        let unit = budget::ControlUnit::metadata()?;
        require(!self.store.poisoned(), "dispatcher_domain_poisoned")?;
        require(
            self.store.outside_workspace(team.selection.journal.root()),
            "dispatcher_domain_inside_workspace",
        )?;
        require(self.pending.len() < 8, "dispatcher_queue_full")?;
        let duplicate = |other: &PreparedTeam| {
            other.enrollment.binding.selection == team.enrollment.binding.selection
                || (other.selection.journal.root() == team.selection.journal.root()
                    && other.selection.plan == team.selection.plan)
        };
        require(
            !self.pending.iter().any(|i| duplicate(&i.team))
                && !self.running.iter().flatten().any(|i| duplicate(&i.team)),
            "dispatcher_duplicate_selection",
        )?;
        team.enrollment.validate(&team.selection, &unit)?;
        let state = Arc::new(AtomicU8::new(0));
        let timings = Arc::new(Mutex::new(QueueTimings::default()));
        let ticket = OwnerTicket {
            port: team.enrollment.port.clone(),
            state: state.clone(),
            timings: timings.clone(),
        };
        self.pending.push_back(Intent {
            team,
            state,
            enqueued: Instant::now(),
            timings,
        });
        Ok(ticket)
    }
    pub(crate) fn pending(&self) -> usize {
        self.pending.len()
    }
    pub(crate) fn occupied(&self) -> usize {
        self.store.slots().iter().filter(|s| s.is_some()).count()
    }
    pub(crate) fn poll(&mut self) -> Result<()> {
        require(!self.store.poisoned(), "dispatcher_domain_poisoned")?;
        self.pending.retain(|i| {
            if i.team.enrollment.eligible().is_err() {
                i.state.store(6, Ordering::Release);
                false
            } else {
                true
            }
        });
        // A STARTING unit must be progressed before unrelated metadata I/O can
        // age it. Only one handshake is in flight on this owner thread.
        let starting_slot = self
            .running
            .iter()
            .position(|r| r.as_ref().is_some_and(|r| r.starting.is_some()));
        for slot in 0..2 {
            if starting_slot.is_some_and(|starting| starting != slot) {
                continue;
            }
            if let Some(active) = self.running[slot].as_mut() {
                if active.team.enrollment.port.cancelled() {
                    if active.state.load(Ordering::Acquire) <= 2 {
                        active.state.store(3, Ordering::Release);
                    }
                    if let Some(host) = active.host.as_mut() {
                        host.close();
                    }
                }
                if let Some(starting) = active.starting.as_mut() {
                    match starting.poll(&active.team.selection) {
                        Ok(false) => {}
                        Ok(true) => {
                            active.host = active.starting.take().map(|s| s.into_owned());
                            active
                                .timings
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .activation_to_handle_us =
                                Some(active.activated.elapsed().as_micros() as u64);
                            active.state.store(2, Ordering::Release);
                        }
                        Err(_error) => {
                            #[cfg(test)]
                            {
                                active.failure = Some(_error.code());
                            }
                            active.host = active.starting.take().map(|s| s.into_owned());
                            active.state.store(4, Ordering::Release);
                        }
                    }
                }
                if active.closed.is_none() && !active.closure_failed {
                    if let Some(host) = active.host.as_mut() {
                        match host.poll_closed_scope() {
                            Ok(Some(closed)) => {
                                active.team.metadata.resources_closed(&closed);
                                active.closed = Some(closed);
                            }
                            Ok(None) => {}
                            Err(_error) => {
                                #[cfg(test)]
                                {
                                    active.failure = Some(_error.code());
                                }
                                active.state.store(4, Ordering::Release);
                                active.closure_failed = true;
                            }
                        }
                    }
                }
                if active.closed.is_some() && !active.settlement_attempted {
                    active.settlement_attempted = true;
                    let _ = self.try_settle(slot);
                }
            }
        }
        if starting_slot.is_some() {
            return Ok(());
        }
        while let Some(slot) = self.store.slots().iter().position(Option::is_none) {
            let Some(head) = self.pending.front() else {
                break;
            };
            // Strict FIFO: same-workspace or externally busy head does NOT spend
            // the second fence just to fail its workspace lock.
            if self.store.slots().iter().flatten().any(|f| {
                f.root == head.team.selection.journal.root()
                    || f.workspace == head.team.selection.plan.workspace_binding
            }) {
                break;
            }
            let unit = budget::ControlUnit::metadata()?;
            let batch_lock = match head.team.selection.journal.batch_lock() {
                Ok(lock) => lock,
                Err(_) => break,
            };
            let intent = self.pending.pop_front().unwrap();
            let now = match intent
                .team
                .enrollment
                .validate(&intent.team.selection, &unit)
            {
                Ok(now) => now,
                Err(_) => {
                    intent.state.store(6, Ordering::Release);
                    continue;
                }
            };
            let mut team = intent.team;
            let selection = team.enrollment.binding.selection.clone();
            intent.state.store(1, Ordering::Release);
            let fence = match self.store.reserve(
                slot,
                selection.clone(),
                team.enrollment.binding.plan.clone(),
                team.selection.journal.root().into(),
                team.selection.plan.workspace_binding.clone(),
                &unit,
            ) {
                Ok(fence) => fence,
                Err(error) => {
                    intent.state.store(4, Ordering::Release);
                    return Err(error);
                }
            };
            let activated = Instant::now();
            {
                let mut timings = intent.timings.lock().unwrap_or_else(|e| e.into_inner());
                timings.enqueue_to_activation_us =
                    Some(intent.enqueued.elapsed().as_micros() as u64);
                #[cfg(test)]
                {
                    timings.activated_at = Some(activated);
                }
            }
            let request = format!("dispatcher-run-{}", fence.generation);
            let start = team
                .selection
                .dispatcher_activation(
                    now,
                    super::host::DispatcherActivation {
                        delegation: team.enrollment.binding.clone(),
                        finalization: FinalizationBinding {
                            version: 1,
                            domain: self.store.domain().into(),
                            slot,
                            generation: fence.generation,
                            selection,
                        },
                        cancellation: team.enrollment.port.clone(),
                        original_anchor: team.enrollment.submitted,
                        batch_lock,
                    },
                    &unit,
                )
                .and_then(|()| super::host::QueuedStart::begin(&mut team.selection, request));
            let mut active = Running {
                team,
                state: intent.state,
                fence,
                host: None,
                starting: None,
                closed: None,
                activated,
                timings: intent.timings,
                settlement_attempted: false,
                closure_failed: false,
                #[cfg(test)]
                operator_ready: false,
                #[cfg(test)]
                failure: None,
            };
            match start {
                Ok(starting) => {
                    active.starting = Some(starting);
                }
                Err(_error) => {
                    #[cfg(test)]
                    {
                        active.failure = Some(_error.code());
                    }
                    active.state.store(4, Ordering::Release);
                }
            }
            self.running[slot] = Some(active);
            return Ok(());
        }
        Ok(())
    }
    pub(crate) fn try_settle(&mut self, slot: usize) -> Result<()> {
        require(!self.store.poisoned(), "dispatcher_domain_poisoned")?;
        let active = self
            .running
            .get_mut(slot)
            .and_then(Option::as_mut)
            .ok_or(crate::Error("dispatcher_no_live_custody"))?;
        let closed = active
            .closed
            .take()
            .ok_or(crate::Error("dispatcher_closure_unknown"))?;
        let settled = match super::settlement::prepare(
            &active.team.selection.journal,
            &*active.team.metadata,
            closed,
            self.store.domain(),
            slot,
            &active.fence,
        ) {
            Ok(proof) => {
                if let Err((error, closed)) = self.store.clear_proven(proof) {
                    #[cfg(test)]
                    {
                        active.failure = Some(error.code());
                    }
                    active.closed = Some(*closed);
                    active.state.store(4, Ordering::Release);
                    return Err(error);
                }
                active
                    .timings
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .activation_to_settled_us = Some(active.activated.elapsed().as_micros() as u64);
                active.state.store(5, Ordering::Release);
                Ok(())
            }
            Err((error, closed)) => {
                #[cfg(test)]
                {
                    active.failure = Some(error.code());
                }
                active.closed = Some(*closed);
                active.state.store(4, Ordering::Release);
                Err(error)
            }
        };
        if settled.is_ok() {
            self.running[slot].take();
        }
        settled
    }
}
impl Drop for Dispatcher {
    fn drop(&mut self) {
        for i in &self.pending {
            i.team.enrollment.port.cancel();
            i.state.store(6, Ordering::Release);
        }
        for r in self.running.iter_mut().flatten() {
            r.team.enrollment.port.cancel();
            r.state.store(4, Ordering::Release);
            if let Some(starting) = r.starting.take() {
                r.host = Some(starting.into_owned());
            }
            if r.closed.is_none() && !r.closure_failed {
                if let Some(host) = r.host.as_mut() {
                    if let Ok(closed) = host.retire_original() {
                        r.team.metadata.resources_closed(&closed);
                        // Retirement cleanup is NOT settlement. This original
                        // custody is discarded and cannot survive a cold open.
                    }
                }
            }
            r.team.metadata.owner_lost();
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;

    #[test]
    fn dispatcher_revocation_closes_actual_gate_and_ipc_without_owner_polling() {
        for cancel_before_binding in [false, true] {
            let port = CancelPort::new();
            let owner = EnrollmentOwner {
                port: port.clone(),
                issuer: None,
            };
            let gate = ExecutionGate::new();
            let (ipc, mut peer) = UnixStream::pair().unwrap();
            peer.set_read_timeout(Some(std::time::Duration::from_secs(1)))
                .unwrap();
            if cancel_before_binding {
                owner.port.cancel();
            }
            port.bind_gate(&gate).unwrap();
            port.bind_ipc(&ipc).unwrap();
            // Ticket-like Arc clones cannot keep the enrollment live after its
            // real lifetime owner is dropped. No Dispatcher::poll runs here.
            let retained = port.clone();
            let started = Instant::now();
            drop(owner);
            assert!(gate.closed());
            assert!(gate.lock_open().is_err());
            assert!(retained.cancelled());
            assert_eq!(peer.read(&mut [0]).unwrap(), 0);
            assert!(started.elapsed() < std::time::Duration::from_secs(1));
        }
    }
}
