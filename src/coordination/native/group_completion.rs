//! Private two-group SourceFamily. The sole Rc backing stays on one actor stack.
use super::{
    authority_domain::{AssociationPin, TrustedBootstrapSelection},
    controller::*,
    historical_read_context::{PinnedFile, ReplaceSelection},
    local_checkpoint::WorkspaceBindingCapture,
    store,
    trust::*,
    types::*,
    *,
};
#[path = "group_completion_audit.rs"]
pub(crate) mod audit;
use crate::{
    native_delivery::wire::Workspace,
    native_profile::FileIdentity,
    native_sources::artifacts::{
        ArtifactBudget, ArtifactStore, BudgetInventory, BudgetReadOrigin, QualifiedBudgetReadView,
    },
    storage::{EvidenceIo, WorkspaceGuard},
    team_controller::{checkpoint_read::*, group_completion as t},
};
use std::{
    cell::{Cell, RefCell},
    path::PathBuf,
    rc::Rc,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
        mpsc,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

struct ClockState {
    now: Arc<AtomicU64>,
    live: AtomicBool,
}
pub(super) struct ClockOwner(Arc<ClockState>);
#[derive(Clone)]
pub(crate) struct ClockPin(Arc<ClockState>);
impl ClockOwner {
    pub(super) fn new() -> Self {
        Self(Arc::new(ClockState {
            now: Arc::new(AtomicU64::new(10)),
            live: AtomicBool::new(true),
        }))
    }
    pub(super) fn pin(&self) -> ClockPin {
        ClockPin(self.0.clone())
    }
}
impl Drop for ClockOwner {
    fn drop(&mut self) {
        self.0.live.store(false, Ordering::Release);
    }
}
impl ClockPin {
    pub(crate) fn scalar(&self) -> Arc<AtomicU64> {
        self.0.now.clone()
    }
    pub(crate) fn same(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
    pub(crate) fn sample(&self) -> crate::Result<u64> {
        let now = self.0.now.load(Ordering::Acquire);
        require(
            self.0.live.load(Ordering::Acquire) && now <= SAFE,
            "group_clock_retired_or_range",
        )?;
        Ok(now)
    }
    fn force(&self, now: u64) {
        self.0.now.store(now, Ordering::Release);
    }
}

pub(crate) trait OwnedWitness: EvidenceIo {
    fn gate_profile(&self) -> Rc<crate::native_profile::NativeProfile>;
    fn gate_callbacks(&self) -> Arc<AtomicUsize>;
    fn checkpoint(&self, actual: BudgetInventory) -> crate::Result<()>;
    fn encoded_bytes(&self) -> crate::Result<usize>;
}
pub(crate) trait Factory: Send + 'static {
    type Io: OwnedWitness;
    fn construct(self, units: &Arc<t::Units>, probe: Arc<Probe>) -> crate::Result<State<Self::Io>>;
}
pub(crate) struct State<I> {
    pub(crate) engine: NativeCoordination,
    pub(crate) budget: ArtifactBudget,
    pub(crate) stores: Vec<Rc<RefCell<ArtifactStore>>>,
    pub(crate) selection: TrustedBootstrapSelection,
    pub(crate) registry: Rc<ControllerSelectionGeneration>,
    pub(crate) owner: PathBuf,
    pub(crate) io: I,
    pub(crate) plan: crate::team_controller::Plan,
    pub(crate) input: t::NativeInput,
    pub(crate) prepared: crate::native_delivery::wire::ExactRef,
    pub(crate) declare: Request,
    pub(crate) protected_ids: Vec<(u64, u64)>,
}
pub(crate) struct GroupKey {
    _allocated: u8,
}
impl GroupKey {
    pub(crate) fn terminal_import() -> Arc<Self> {
        Arc::new(Self { _allocated: 1 })
    }
}
struct MemberWitness {
    group: Arc<GroupKey>,
    record: ExactRef,
    revision: usize,
    units: Arc<t::Units>,
}
pub(crate) struct GroupCheckpointBinding {
    group: Arc<GroupKey>,
    target: Arc<t::Target>,
    members: [MemberWitness; 2],
    origin: BudgetReadOrigin,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Fault {
    None,
    MissingMember,
    ReorderedMember,
    DuplicateMember,
    ForeignGroup,
    ForeignUnit,
    Member2BeforeWrite,
    Member2Witness,
    ParentBeforeStage,
    ParentBeforeConfirm,
    ParentAfterCommit,
    ParentPanic,
    ActorPanic,
    DropCompletion,
    LateCompletion,
    LostAcceptReply,
    ForkLogInode,
    ForkLogPrefix,
    ExtraTFrame,
    KDrift,
    EarlyRetirement,
    ClockRegress,
    ClockExpired,
    FenceBeforeConsume,
    FenceAfterConsume,
    FenceBeforeG2,
    OwnerDrop,
    StopClone,
    RawStop,
    GateBusy,
    GatePoison,
    ParentFenceInjection,
    ForeignCompletion,
    ForeignCheckpoint,
    ReplayCompletion,
    JournalUncertain,
    ForeignJournal,
    ForeignFork,
    HostAfterStage,
    HostAfterConfirm,
    HostCommitAckLost,
    HostSecondBodyOversize,
    HostWrongConfirmFd,
    HostAfterCleanup,
    HostStealWorking,
    HostUnknownTemporary,
    HostProvenUncreated,
    HostCreatedUnknown,
    HostPostSyncFence,
    HostStageAckBodyOversize,
    HostCommitBodyOversize,
    HostReadFrameVersion,
    ForeignContinuation,
    FenceBetweenMembers,
    ExistingG2Key,
    G2ClockRegress,
    G2FreshClock,
    G2AfterCommit,
    DelayedRead,
    DelayedPublication,
    NormalRejectedControl,
    FutureCommand,
    ForeignClock,
    SealedBeginError,
    SealedBeginPanic,
    ReceiverTimeout,
    ForeignAdmission,
}
#[derive(Default)]
pub(crate) struct Probe {
    pub(crate) setup: AtomicBool,
    pub(crate) active_before_verify: AtomicBool,
    pub(crate) members: AtomicUsize,
    pub(crate) physical_k: AtomicUsize,
    pub(crate) parent_committed: AtomicBool,
    pub(crate) parent_retired: AtomicBool,
    pub(crate) actor_read: AtomicBool,
    pub(crate) consumed: AtomicBool,
    pub(crate) accepted: AtomicBool,
    pub(crate) g2: AtomicBool,
    pub(crate) fault_hit: AtomicBool,
    pub(crate) released: AtomicBool,
    pub(crate) joined: AtomicBool,
    pub(crate) selected_descriptors: AtomicUsize,
    pub(crate) captured_bytes: AtomicUsize,
    pub(crate) completion_issued: AtomicBool,
    pub(crate) panic_revoked: AtomicBool,
    pub(crate) verifier_entries: AtomicUsize,
    pub(crate) io_entered: AtomicBool,
    pub(crate) io_fenced_while_owned: AtomicBool,
    pub(crate) stop_was_false: AtomicBool,
    pub(crate) witness_collision: AtomicBool,
    pub(crate) facts: Mutex<PublicationTruth>,
    pub(crate) terminal_closed: AtomicBool,
    pub(crate) granted: AtomicBool,
    pub(crate) phase_closed: AtomicBool,
    pub(crate) drained: AtomicBool,
    pub(crate) projection_acquired: AtomicBool,
    pub(crate) actor_read_started: AtomicBool,
    pub(crate) actor_resources_checked: AtomicBool,
    pub(crate) retired_binding_checked: AtomicBool,
    pub(crate) gate_try_reached: AtomicBool,
    pub(crate) receiver_timeout: AtomicBool,
    pub(crate) caller_abort_unit_valid: AtomicBool,
    pub(crate) early_release_observed: AtomicBool,
}
#[derive(Clone, Debug)]
pub(crate) struct Accounting {
    pub(crate) inventory: BudgetInventory,
    pub(crate) claimed: (usize, usize),
}
#[derive(Clone, Default, Debug)]
pub(crate) struct MemberTruth {
    pub(crate) attempted: bool,
    pub(crate) report: Option<MutationReport>,
    pub(crate) before: Option<Accounting>,
    pub(crate) after: Option<Accounting>,
    pub(crate) qualified_accounting: Option<Accounting>,
    pub(crate) witness: bool,
    pub(crate) pair_bytes: usize,
    pub(crate) witness_bytes: usize,
    pub(crate) error: Option<&'static str>,
}
#[derive(Clone, Default, Debug)]
pub(crate) struct PublicationTruth {
    pub(crate) members: [MemberTruth; 2],
    pub(crate) g2: MemberTruth,
    pub(crate) t: t::PublicationTruth,
    pub(crate) after_error: Option<Accounting>,
    pub(crate) normal_rejected_members_only: bool,
    pub(crate) parent_qualification_error: Option<&'static str>,
    pub(crate) host: Option<super::host_import::HostAudit>,
}
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum AdmissionTruth {
    TerminalClosed,
    NormalFencedBeforeClose,
}
pub(crate) struct QualificationTruth {
    pub(crate) completion_issued: bool,
    pub(crate) parent_retired: bool,
    pub(crate) actor_read: bool,
    pub(crate) consumed: bool,
    pub(crate) parent_accepted: bool,
    pub(crate) g2_qualified: bool,
}
pub(crate) struct CustodyTruth {
    pub(crate) released: bool,
    pub(crate) joined: bool,
    pub(crate) teardown_fence: bool,
    pub(crate) io_entered: bool,
    pub(crate) io_fenced_while_owned: bool,
    pub(crate) parent_retired: bool,
    pub(crate) phase_closed: bool,
    pub(crate) drained: bool,
}
/// Conservative SUM of this closed fixture's owned components, including
/// mutually exclusive setup/negative/transient phases. Not a process FD peak.
pub(crate) const ROOT_DESCRIPTOR_COMPONENTS: [(&str, usize); 19] = [
    ("four_profiles_store_and_two_executables", 4 * 3),
    ("selected_input_executable", 1),
    ("bootstrap_domain_and_selector_observation", 3),
    ("enrolled_native_parent_and_journal", 2),
    ("retained_live_owner_batch_lock", 1),
    ("parent_t_original_resources", 9),
    ("actor_t_original_and_appended_read_set", 12),
    ("native_six_frame_prefix_and_catalog", 7),
    (
        "native_ten_frames_two_owner_records_four_directories",
        10 + 2 + 4,
    ),
    ("fixed_ledger_four_files_three_directories", 4 + 3),
    ("negative_distinct_original_t_fork", 10),
    ("replacement_profile_construction_overlap", 3),
    ("setup_four_ledger_writes_selector_and_entropy", 4 + 1 + 1),
    ("parent_and_actor_workspace_locks", 2),
    ("domain_ledger_reread_files_and_directories", 4 + 3),
    ("native_runtime_selected_read_lock_and_file", 2),
    ("native_temp_witness_temp_directory_sync_read", 4),
    ("t_canonical_frame_log_and_three_directory_iterators", 5),
    ("t_anonymous_log_reread_and_directory_sync", 4),
];
pub(crate) fn root_descriptor_bound() -> usize {
    ROOT_DESCRIPTOR_COMPONENTS.iter().map(|(_, n)| n).sum()
}
pub(crate) const STORAGE_CEILINGS: [(usize, usize, usize); 2] = [
    (64 * MIB, 256, 16), // K retained + reserved + temporary accounting.
    (16 * MIB, 256, 16), // T's existing publication/inventory ceiling.
];
pub(crate) struct Audit {
    pub(crate) probe: Arc<Probe>,
    pub(crate) error: Option<&'static str>,
    pub(crate) fenced: bool,
    pub(crate) publication: PublicationTruth,
    pub(crate) qualification: QualificationTruth,
    pub(crate) admission: AdmissionTruth,
    pub(crate) custody: CustodyTruth,
}
fn accounting(budget: &ArtifactBudget, guard: &WorkspaceGuard) -> crate::Result<Accounting> {
    Ok(Accounting {
        inventory: budget.inventory(guard)?,
        claimed: budget.controlled_claimed()?,
    })
}
struct Phase {
    live: AtomicBool,
    parent_retired: AtomicBool,
    consumed: AtomicBool,
    target: Arc<t::Target>,
}
struct PhaseClose {
    phase: Arc<Phase>,
    fence: t::FencePin,
    armed: bool,
    probe: Arc<Probe>,
}
impl Drop for PhaseClose {
    fn drop(&mut self) {
        if self.armed {
            self.fence.fence();
            self.phase.live.store(false, Ordering::Release);
            self.probe.phase_closed.store(true, Ordering::Release);
        }
    }
}
struct ActorFence(t::FencePin);
impl Drop for ActorFence {
    fn drop(&mut self) {
        self.0.fence();
    }
}
pub(crate) struct Capsule {
    binding: GroupCheckpointBinding,
    proof: ControllerProjection,
    first: store::ReadObservation,
    material: MaterialWindow,
    query: ProgressQuery,
    last: Cell<u64>,
    root: PathBuf,
    identity: FileIdentity,
    workspace: Workspace,
    authority: String,
    batches: Vec<SelectedBatchAuthority>,
    directory: Arc<super::directory::EnrolledJournalDirectory>,
    domain: Arc<AssociationPin>,
    registry: ControllerSelectionRevocation,
    inventory: GroupInventory,
    ledger: WorkspaceBindingCapture,
    view: QualifiedBudgetReadView,
    phase: Arc<Phase>,
    probe: Arc<Probe>,
    protected_ids: Vec<(u64, u64)>,
}
enum GroupInventory {
    Ordinary(Box<ReplaceSelection>),
    Host(Box<super::host_import::HostRead>),
}
impl GroupInventory {
    fn check(&self) -> crate::Result<()> {
        match self {
            Self::Ordinary(i) => i.check(),
            Self::Host(i) => i.check(),
        }
    }
    fn identities(&self) -> crate::Result<Vec<(u64, u64)>> {
        match self {
            Self::Ordinary(i) => i.identities(),
            Self::Host(i) => i.identities(),
        }
    }
    fn verify(&self, r: &InventoryRequirement<'_>, a: BudgetInventory) -> crate::Result<Vec<u64>> {
        match self {
            Self::Ordinary(i) => i.verify(r, a),
            Self::Host(i) => i.verify(r, a),
        }
    }
    fn capture_cost(&self) -> (usize, usize) {
        match self {
            Self::Ordinary(i) => i.capture_cost(),
            Self::Host(i) => i.capture_cost(),
        }
    }
}
impl Capsule {
    pub(crate) fn pre_publish(&self) -> crate::Result<()> {
        self.pure()?;
        self.target().scope_check(&self.target().fence)
    }
    pub(crate) fn group(&self) -> Arc<GroupKey> {
        self.binding.group.clone()
    }
    pub(crate) fn note_fault(&self) {
        self.probe.fault_hit.store(true, Ordering::Release);
    }
    pub(crate) fn proof(&self) -> &ControllerProjection {
        &self.proof
    }
    pub(crate) fn target(&self) -> &Arc<t::Target> {
        &self.binding.target
    }
    fn pure(&self) -> crate::Result<()> {
        require(
            self.phase.live.load(Ordering::Acquire)
                && !self.target().fence.is_fenced()
                && Arc::ptr_eq(&self.binding.target, &self.phase.target)
                && self.registry.live()
                && self.domain.matches(&self.proof.domain)
                && self.binding.members.iter().enumerate().all(|(i, m)| {
                    Arc::ptr_eq(&m.group, &self.binding.group)
                        && m.revision == 8 + 2 * i
                        && Arc::ptr_eq(&m.units, &self.target().units)
                }),
            "group_capsule_binding",
        )?;
        self.view.require_origin(&self.binding.origin)?;
        require(
            self.binding.members[0].record != self.binding.members[1].record,
            "group_duplicate_record",
        )?;
        self.domain.check()?;
        self.proof.check()
    }
    fn cut(&self) -> crate::Result<()> {
        let now = self.target().clock.sample()?;
        self.target().units.check()?;
        require(
            now >= self.last.get() && self.material.valid_at(now),
            "group_original_material_clock",
        )?;
        self.target().pure_owner(now)?;
        self.pure()?;
        self.target().advance_clock(&self.target().clock, now)?;
        self.last.set(now);
        Ok(())
    }
    pub(crate) fn validate(&self, guard: &WorkspaceGuard) -> crate::Result<()> {
        store::validate_composer_reserve_imported_projection_read(
            self,
            &self.proof,
            &self.query,
            &self.material,
            guard,
            &self.target().units.k,
        )
        .map_err(uncertain)?;
        require(
            store::reread_matches_read(&self.read_binding(), &self.first, &self.target().units.k)
                .map_err(uncertain)?,
            "group_first_observation",
        )?;
        self.inventory.check()?;
        self.ledger.check()?;
        let mut forbidden = self.inventory.identities()?;
        forbidden.extend(self.ledger.identities()?);
        forbidden.extend(self.protected_ids.iter().copied());
        self.target().validate_resources(&forbidden)?;
        if self.phase.parent_retired.load(Ordering::Acquire)
            && self.probe.actor_read.load(Ordering::Acquire)
        {
            self.probe
                .actor_resources_checked
                .store(true, Ordering::Release);
        }
        self.cut()
    }
    pub(crate) fn check_checkpoint(&self, checkpoint: &serde_json::Value) -> crate::Result<()> {
        let role = checkpoint["roles"]
            .as_array()
            .and_then(|roles| {
                roles
                    .iter()
                    .find(|r| r["caller"] == serde_json::json!(self.target().plan.roles[2].caller))
            })
            .ok_or(crate::Error("group_composer_checkpoint"))?;
        let mut expected: Vec<_> = self
            .binding
            .members
            .iter()
            .map(|m| m.record.clone())
            .collect();
        expected.sort();
        let mut actual: Vec<ExactRef> = serde_json::from_value(role["evidence_refs"].clone())?;
        actual.sort();
        require(
            actual == expected
                && role["assignment_revision"] == 1
                && role["reservation_ref"].is_object()
                && role["operations"]["reserve"].is_null()
                && role["operations"]["admit"].is_null()
                && role["operations"]["cancel"].is_null()
                && self.target().matches_owner(checkpoint),
            "group_checkpoint_member_refs",
        )
    }
    pub(crate) fn parent_fault(
        &self,
        at: crate::team_controller::local_checkpoint::Boundary,
        fault: Fault,
    ) -> crate::Result<()> {
        use crate::team_controller::local_checkpoint::Boundary::*;
        if at == AfterOrdinary && fault == Fault::HostReadFrameVersion {
            let GroupInventory::Host(read) = &self.inventory else {
                return Err(crate::Error("group_host_read_fault_route"));
            };
            read.change_frame_version_for_fault()?;
            require(
                read.check()
                    .err()
                    .is_some_and(|e| e.code() == "host_import_owned_version"),
                "group_host_version_not_rejected",
            )?;
            self.probe.fault_hit.store(true, Ordering::Release);
            return Err(crate::Error("group_host_read_version_after_commit"));
        }
        if matches!(
            (at, fault),
            (BeforeStage, Fault::ParentBeforeStage)
                | (BeforeConfirm, Fault::ParentBeforeConfirm)
                | (AfterOrdinary, Fault::ParentAfterCommit)
        ) {
            self.probe.fault_hit.store(true, Ordering::Release);
            return Err(crate::Error("group_parent_qualification_fault"));
        }
        if at == AfterOrdinary && fault == Fault::ParentPanic {
            self.probe.fault_hit.store(true, Ordering::Release);
            panic!("controlled group parent unwind");
        }
        Ok(())
    }
    pub(crate) fn retire_parent(self) -> ReturnedRead {
        self.phase.parent_retired.store(true, Ordering::Release);
        self.probe.parent_retired.store(true, Ordering::Release);
        ReturnedRead(self)
    }
}
pub(crate) struct ReturnedRead(Capsule);
impl ReturnedRead {
    pub(crate) fn note_completion_issued(&self) {
        self.0
            .probe
            .completion_issued
            .store(true, Ordering::Release);
    }
    pub(crate) fn group(&self) -> Arc<GroupKey> {
        self.0.binding.group.clone()
    }
    pub(crate) fn final_parent_cut(&self) -> crate::Result<()> {
        require(
            self.0.phase.parent_retired.load(Ordering::Acquire),
            "group_parent_retirement",
        )?;
        self.0.cut()
    }
}
fn uncertain(_: types::Error) -> crate::Error {
    crate::Error("group_native_read")
}
fn native_error(_: crate::Error) -> types::Error {
    types::Error::new(Reason::StorageUncertain)
}
impl HistoricalReadSource for Capsule {
    fn read_binding(&self) -> NativeReadBinding<'_> {
        NativeReadBinding {
            root: &self.root,
            root_identity: &self.identity,
            workspace: &self.workspace,
            authority: &self.authority,
            batches: &self.batches,
            directory: Some(&self.directory),
        }
    }
    fn admit(&self, b: &EffectBudget) -> NativeResult<Arc<AssociationPin>> {
        require(
            std::ptr::eq(b, self.target().units.k.as_ref()),
            "group_native_budget_identity",
        )
        .map_err(native_error)?;
        self.pure().map_err(native_error)?;
        if let GroupInventory::Host(read) = &self.inventory {
            let actual = read.admit(&self.binding.origin).map_err(native_error)?;
            require(
                actual.matches(&self.domain),
                "group_host_original_read_scope",
            )
            .map_err(native_error)?;
        }
        self.domain.admit().map_err(native_error)?;
        Ok(self.domain.clone())
    }
    fn authorize_read(&self) -> crate::Result<()> {
        self.pure()
    }
    fn validate_binding(&self, g: &WorkspaceGuard) -> crate::Result<()> {
        self.read_binding().validate(g)?;
        self.inventory.check()
    }
    fn accounting(&self, g: &WorkspaceGuard) -> crate::Result<BudgetInventory> {
        self.view.require_origin(&self.binding.origin)?;
        self.view.inventory(g)
    }
    fn inventory(
        &self,
        g: &WorkspaceGuard,
        h: &store::History,
        _: &EffectBudget,
    ) -> NativeResult<Vec<u64>> {
        store::validate_read_inventory(
            &self.read_binding(),
            h,
            self.accounting(g).map_err(native_error)?,
            |r, a| self.inventory.verify(r, a),
        )
    }
    fn check_final(&self) -> crate::Result<()> {
        self.pure()
    }
}
impl store::ComposerReserveImportedReadSource for Capsule {
    fn authorize_composer_reserve_imported_projection(
        &self,
        p: &ControllerProjection,
        q: &ProgressQuery,
        w: &MaterialWindow,
        b: &EffectBudget,
    ) -> crate::Result<()> {
        require(
            std::ptr::eq(p, &self.proof)
                && std::ptr::eq(w, &self.material)
                && *q == self.query
                && std::ptr::eq(b, self.target().units.k.as_ref()),
            "group_projection_purpose",
        )?;
        self.pure()
    }
}

struct ActorPort<'a, I> {
    io: &'a I,
    budget: &'a ArtifactBudget,
    units: &'a Arc<t::Units>,
    group: Arc<GroupKey>,
    members: [Option<MemberWitness>; 2],
    prefix: &'a [PinnedFile],
    fault: Fault,
    probe: Arc<Probe>,
    fence: t::FencePin,
    normal_control: bool,
    host: Option<&'a mut super::host_import::Host<crate::storage::SystemEvidenceIo>>,
}
fn qualified<I: OwnedWitness>(
    engine: &NativeCoordination,
    io: &I,
    budget: &ArtifactBudget,
    unit: &EffectBudget,
    report: &MutationReport,
    expected: usize,
    key: &str,
) -> crate::Result<(ExactRef, usize, usize)> {
    require(
        report.durability == Durability::Committed && report.receipt.outcome == Outcome::Recorded,
        "group_recorded_committed",
    )?;
    let guard = unit.guard(&engine.caller().root)?;
    require(
        budget
            .read_origin()?
            .matches(&engine.caller().budget.read_origin()?),
        "group_allocator_identity",
    )?;
    io.checkpoint(budget.inventory(&guard)?)?;
    let h = store::load_with_budget(engine.caller(), Some(unit)).map_err(uncertain)?;
    let entry = h
        .entries
        .get(key)
        .ok_or(crate::Error("group_member_entry"))?;
    require(
        h.frames == expected
            && h.pending.is_none()
            && entry.confirmed
            && entry.stage.receipt.as_ref() == Some(&report.receipt)
            && store::inventory(engine.caller(), &guard, &h)
                .map_err(uncertain)?
                .is_empty(),
        "group_member_actual_history",
    )?;
    let record = report
        .receipt
        .record_ref
        .clone()
        .ok_or(crate::Error("group_member_record"))?;
    let bytes = encode(&entry.stage)?.len() + encode(&store::confirmation(entry))?.len();
    let witness_bytes = io.encoded_bytes()?;
    drop(guard);
    unit.check()?;
    Ok((record, bytes, witness_bytes))
}
impl<I: OwnedWitness> crate::team_controller::CoordinationPort for ActorPort<'_, I> {
    fn select_native_read(
        &mut self,
        _: &NativeCoordination,
        _: &ImportHeader,
        _: &EffectBudget,
    ) -> NativeResult<()> {
        self.fence.require_active_reserve().map_err(native_error)?;
        self.probe.verifier_entries.fetch_add(1, Ordering::AcqRel);
        Ok(())
    }
    fn apply(
        &mut self,
        _: &mut NativeCoordination,
        _: &[u8],
        _: &EffectBudget,
    ) -> NativeResult<MutationReport> {
        Err(types::Error::new(Reason::Unauthorized))
    }
    fn import(
        &mut self,
        engine: &mut NativeCoordination,
        header: ImportHeader,
        evidence: &crate::native_profile::VerifiedNativeEvidence,
        budget: &EffectBudget,
    ) -> NativeResult<MutationReport> {
        let execute = || -> crate::Result<(MutationReport, MemberWitness)> {
            self.fence.require_active_reserve()?;
            self.units.check()?;
            require(
                std::ptr::eq(budget, self.units.k.as_ref()),
                "group_member_original_unit",
            )?;
            let index = self.members.iter().take_while(|m| m.is_some()).count();
            require(
                index < 2
                    && header.expected_revision == 6 + 2 * index as u64
                    && evidence.record()["kind"]
                        == if index == 0 { "receipt" } else { "observation" },
                "group_member_order",
            )?;
            if let Some(host) = self.host.as_deref_mut() {
                let access = host.access();
                let key = header.request_id.clone();
                let guard = budget.guard(&engine.caller().root)?;
                let before = accounting(self.budget, &guard)?;
                drop(guard);
                {
                    let mut facts = self.probe.facts.lock().unwrap();
                    facts.members[index].attempted = true;
                    facts.members[index].before = Some(before);
                }
                if index == 1 && self.fault == Fault::Member2BeforeWrite {
                    self.probe.fault_hit.store(true, Ordering::Release);
                    return Err(crate::Error("group_member2_before_write"));
                }
                host.check_public_entries(engine, &header, evidence)?;
                super::host_import::terminal_import_diagnostic(
                    super::host_import::TerminalImportDiagnostic::PortBeforeImport,
                    None,
                    None,
                );
                let product = access.import(engine, header, evidence, host);
                match &product {
                    Ok(_) => super::host_import::terminal_import_diagnostic(
                        super::host_import::TerminalImportDiagnostic::PortImportOk,
                        None,
                        None,
                    ),
                    Err(error) => super::host_import::terminal_import_diagnostic(
                        super::host_import::TerminalImportDiagnostic::PortImportError,
                        None,
                        Some(&error.reason),
                    ),
                }
                let product = product.map_err(uncertain)?;
                let report = product.report;
                self.probe.facts.lock().unwrap().members[index].report = Some(report.clone());
                if index == 1 && self.fault == Fault::Member2Witness {
                    self.probe.fault_hit.store(true, Ordering::Release);
                    return Err(crate::Error("group_host_member2_witness"));
                }
                product.ack.check()?;
                require(
                    product.ack.member() == index
                        && report.receipt.request_id == key
                        && report.durability == Durability::Committed
                        && report.receipt.outcome == Outcome::Recorded,
                    "group_host_member_intersection",
                )?;
                // B returns only after its canonical visible-history/inventory
                // check and same-packet ACK check. Do not issue an extra Progress
                // after member two: only the one final Projection is then legal.
                require(
                    report.current_revision == 8 + 2 * index as u64,
                    "group_host_visible_revision",
                )?;
                let guard = budget.guard(&engine.caller().root)?;
                let after = accounting(self.budget, &guard)?;
                drop(guard);
                let record = report
                    .receipt
                    .record_ref
                    .clone()
                    .ok_or(crate::Error("group_host_member_record"))?;
                let bytes = host.member_bytes(index)?;
                {
                    let mut facts = self.probe.facts.lock().unwrap();
                    facts.members[index].after = Some(after.clone());
                    facts.members[index].qualified_accounting = Some(after);
                    facts.members[index].witness = true;
                    facts.members[index].pair_bytes = bytes;
                    facts.members[index].witness_bytes = host.ledger_bytes();
                }
                self.probe
                    .physical_k
                    .store(8 + 2 * index, Ordering::Release);
                for pin in self.prefix {
                    pin.check()?;
                }
                product.ack.check()?;
                self.units.check()?;
                return Ok((
                    report,
                    MemberWitness {
                        group: self.group.clone(),
                        record,
                        revision: 8 + 2 * index,
                        units: self.units.clone(),
                    },
                ));
            }
            let guard = budget.guard(&engine.caller().root)?;
            let before = accounting(self.budget, &guard)?;
            {
                let mut facts = self.probe.facts.lock().unwrap();
                facts.members[index].attempted = true;
                facts.members[index].before = Some(before);
            }
            let h = store::load_with_budget(engine.caller(), Some(budget)).map_err(uncertain)?;
            require(
                h.frames == 6 + 2 * index && !h.entries.contains_key(&header.request_id),
                "group_member_fresh_key",
            )?;
            drop(h);
            drop(guard);
            if index == 1 && self.fault == Fault::Member2BeforeWrite {
                self.probe.fault_hit.store(true, Ordering::Release);
                return Err(crate::Error("group_member2_before_write"));
            }
            let key = header.request_id.clone();
            self.fence.require_active_reserve()?;
            let report = engine
                .controller_import_with(header, evidence, budget, self.io)
                .map_err(uncertain)?;
            self.probe.facts.lock().unwrap().members[index].report = Some(report.clone());
            let guard = WorkspaceGuard::existing(&engine.caller().root, Duration::ZERO)?;
            self.probe.facts.lock().unwrap().members[index].after =
                Some(accounting(self.budget, &guard)?);
            drop(guard);
            if report.durability == Durability::Committed {
                self.probe
                    .physical_k
                    .store(8 + 2 * index, Ordering::Release);
            }
            let (record, bytes, witness_bytes) = qualified(
                engine,
                self.io,
                self.budget,
                budget,
                &report,
                8 + 2 * index,
                &key,
            )?;
            let guard = WorkspaceGuard::existing(&engine.caller().root, Duration::ZERO)?;
            self.probe.facts.lock().unwrap().members[index].qualified_accounting =
                Some(accounting(self.budget, &guard)?);
            drop(guard);
            {
                let mut facts = self.probe.facts.lock().unwrap();
                facts.members[index].witness = true;
                facts.members[index].pair_bytes = bytes;
                facts.members[index].witness_bytes = witness_bytes;
            }
            for pin in self.prefix {
                pin.check()?;
            }
            self.units.check()?;
            self.fence.require_active_reserve()?;
            Ok((
                report,
                MemberWitness {
                    group: self.group.clone(),
                    record,
                    revision: 8 + 2 * index,
                    units: self.units.clone(),
                },
            ))
        };
        let (report, member) = execute()
            .inspect_err(|error| {
                let index = self
                    .members
                    .iter()
                    .take_while(|m| m.is_some())
                    .count()
                    .min(1);
                self.probe.facts.lock().unwrap().members[index].error = Some(error.code());
                self.fence.fence();
            })
            .map_err(native_error)?;
        if self.normal_control {
            return Ok(report);
        }
        let index = self.members.iter().take_while(|m| m.is_some()).count();
        self.members[index] = Some(member);
        self.probe.members.store(index + 1, Ordering::Release);
        if index == 0 && self.fault == Fault::FenceBetweenMembers {
            self.probe
                .stop_was_false
                .store(!self.units.t.stop().is_closed(), Ordering::Release);
            self.probe.fault_hit.store(true, Ordering::Release);
            self.fence.fence();
        }
        Ok(report)
    }
}
pub(crate) struct ContinuationPermit {
    group: Arc<GroupKey>,
    target: Arc<t::Target>,
    fence: t::FencePin,
    armed: bool,
    floor: u64,
}
impl ContinuationPermit {
    pub(crate) fn clock_floor(&self) -> u64 {
        self.floor
    }
    pub(crate) fn check_parent(
        &self,
        target: &Arc<t::Target>,
        group: &Arc<GroupKey>,
        fence: &t::FencePin,
    ) -> crate::Result<()> {
        require(
            self.armed
                && Arc::ptr_eq(target, &self.target)
                && Arc::ptr_eq(group, &self.group)
                && self.fence.same(fence),
            "group_accept_original_permit",
        )?;
        target.scope_check(fence)
    }
}
impl Drop for ContinuationPermit {
    fn drop(&mut self) {
        if self.armed {
            self.fence.fence();
        }
    }
}
enum Command {
    Begin(Arc<t::Target>, CheckpointReadSelection),
    Complete(t::ParentReply),
    Continue(ContinuationPermit, Arc<t::Units>),
}
enum Reply {
    Ready(ClockPin),
    Capsule(Box<Capsule>),
    Accepted(ContinuationPermit),
    TerminalAccepted(TerminalAcceptance),
    Failed(&'static str),
    PanicRevoked,
}
pub(crate) struct TerminalAcceptance {
    group: Arc<GroupKey>,
    target: Arc<t::Target>,
    floor: u64,
}
impl TerminalAcceptance {
    pub(crate) fn check_parent(&self, target: &Arc<t::Target>) -> crate::Result<u64> {
        require(
            Arc::ptr_eq(target, &self.target),
            "group_terminal_accept_target",
        )?;
        target.require_import_group(&self.group)?;
        Ok(self.floor)
    }
}
struct Session {
    tx: Option<mpsc::SyncSender<Command>>,
    rx: Option<mpsc::Receiver<Reply>>,
    actor: Option<JoinHandle<crate::Result<()>>>,
    fence: t::FencePin,
    probe: Arc<Probe>,
}
impl Drop for Session {
    fn drop(&mut self) {
        self.fence.fence();
        // Drop transferred FD/capsule custody BEFORE disconnecting the actor wait.
        drop(self.rx.take());
        drop(self.tx.take());
        if let Some(actor) = self.actor.take() {
            let _ = actor.join();
        }
        self.probe.joined.store(true, Ordering::Release);
    }
}
fn receive<T>(rx: &mpsc::Receiver<T>, units: &t::Units, fence: &t::FencePin) -> crate::Result<T> {
    loop {
        if let Err(e) = units.check() {
            fence.fence();
            return Err(e);
        }
        match rx.recv_timeout(Duration::from_millis(5)) {
            Ok(v) => {
                if let Err(e) = units.check() {
                    fence.fence();
                    return Err(e);
                }
                return Ok(v);
            }
            Err(mpsc::RecvTimeoutError::Timeout) => (),
            Err(_) => return Err(crate::Error("group_channel_closed")),
        }
    }
}
fn receive_reply(
    rx: &mpsc::Receiver<Reply>,
    units: &t::Units,
    fence: &t::FencePin,
) -> crate::Result<Reply> {
    match receive(rx, units, fence)? {
        Reply::Failed(code) => Err(crate::Error(code)),
        reply => Ok(reply),
    }
}
pub(crate) fn run<F: Factory>(
    factory: F,
    parent: &mut t::Parent,
    admission: t::NormalAdmission,
    fault: Fault,
) -> crate::Result<Audit> {
    require(
        admission.disposition() == t::CompletionDisposition::FollowVerify,
        "group_terminal_host_route_required",
    )?;
    run_selected(factory, parent, admission, fault)
}
pub(crate) fn run_terminal<F: Factory>(
    factory: F,
    parent: &mut t::Parent,
    admission: t::NormalAdmission,
    fault: Fault,
) -> crate::Result<Audit> {
    require(
        admission.disposition() == t::CompletionDisposition::Terminal,
        "group_terminal_disposition_required",
    )?;
    run_selected(factory, parent, admission, fault)
}
fn run_selected<F: Factory>(
    factory: F,
    parent: &mut t::Parent,
    admission: t::NormalAdmission,
    fault: Fault,
) -> crate::Result<Audit> {
    let terminal = admission.disposition() == t::CompletionDisposition::Terminal;
    parent.authorize_admission(&admission)?;
    let probe = Arc::new(Probe::default());
    let fence = admission.fence_pin();
    let (tx, command) = mpsc::sync_channel(1);
    let (reply, rx) = mpsc::sync_channel(1);
    let setup = parent.setup.clone();
    let actor_probe = probe.clone();
    let actor_fence = fence.clone();
    let actor_setup = setup.clone();
    let actor = thread::spawn(move || {
        let result = actor(
            factory,
            actor_setup,
            admission,
            command,
            reply,
            fault,
            actor_probe,
        );
        if result.is_err() {
            actor_fence.fence();
        }
        result
    });
    let mut session = Session {
        tx: Some(tx),
        rx: Some(rx),
        actor: Some(actor),
        fence: fence.clone(),
        probe: probe.clone(),
    };
    let result = (|| -> crate::Result<()> {
        let Reply::Ready(clock) = receive_reply(session.rx.as_ref().unwrap(), &setup, &fence)?
        else {
            return Err(crate::Error("group_setup_reply"));
        };
        let (target, mut read) = parent.start(clock)?;
        probe.facts.lock().unwrap().t = target.baseline_publication();
        if fault == Fault::ForeignFork {
            read = parent.foreign_fork_for_fault(&target)?;
            probe.fault_hit.store(true, Ordering::Release);
        }
        session
            .tx
            .as_ref()
            .unwrap()
            .try_send(Command::Begin(target.clone(), read))
            .map_err(|_| crate::Error("group_begin_channel"))?;
        if fault == Fault::ReceiverTimeout {
            while !probe.io_entered.load(Ordering::Acquire) {
                target.units.check()?;
                thread::yield_now();
            }
            let caller_cut = Instant::now().min(target.units.t.deadline());
            match session
                .rx
                .as_ref()
                .unwrap()
                .recv_timeout(caller_cut.saturating_duration_since(Instant::now()))
            {
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    fence.fence();
                    probe.receiver_timeout.store(true, Ordering::Release);
                    probe
                        .caller_abort_unit_valid
                        .store(target.units.check().is_ok(), Ordering::Release);
                    probe.fault_hit.store(true, Ordering::Release);
                    // Let the I/O control witness observe the already-installed
                    // fence before teardown joins; this never extends G1's cut.
                    while !probe.io_fenced_while_owned.load(Ordering::Acquire)
                        && Instant::now() < target.units.t.deadline()
                    {
                        thread::yield_now();
                    }
                    return Err(crate::Error("group_caller_receive_timeout"));
                }
                _ => return Err(crate::Error("group_timeout_boundary_not_reached")),
            }
        }
        let Reply::Capsule(capsule) =
            receive_reply(session.rx.as_ref().unwrap(), &target.units, &fence)?
        else {
            return Err(crate::Error("group_capsule_reply"));
        };
        if fault == Fault::ActorPanic {
            require(
                matches!(
                    receive_reply(session.rx.as_ref().unwrap(), &target.units, &fence)?,
                    Reply::PanicRevoked
                ),
                "group_panic_revocation_handshake",
            )?;
        }
        if fault == Fault::FutureCommand {
            // No future unit, payload or command is constructed before this gate.
            require(
                parent
                    .authorize_continuation_transport(&target)
                    .err()
                    .is_some_and(|e| e.code() == "group_parent_reply_unhandled"),
                "group_future_command_not_busy",
            )?;
            require(
                parent
                    .next_units(&target)
                    .err()
                    .is_some_and(|e| e.code() == "group_parent_reply_unhandled"),
                "group_future_unit_not_busy",
            )?;
            probe.fault_hit.store(true, Ordering::Release);
        }
        if matches!(fault, Fault::G2ClockRegress | Fault::G2FreshClock) {
            capsule.target().clock.force(20);
        }
        let mut completion = parent.publish(*capsule, fault);
        probe.facts.lock().unwrap().t = completion.publication.clone();
        probe.facts.lock().unwrap().parent_qualification_error = completion.error;
        probe
            .parent_committed
            .store(completion.committed(), Ordering::Release);
        let qualified_completion = completion.completion.is_some()
            && completion.committed()
            && completion.error.is_none()
            && probe.projection_acquired.load(Ordering::Acquire)
            && probe.parent_retired.load(Ordering::Acquire);
        match fault {
            Fault::DropCompletion => {
                if qualified_completion && completion.completion.take().is_some() {
                    probe.fault_hit.store(true, Ordering::Release);
                    parent.fence();
                }
            }
            Fault::LateCompletion => {
                if qualified_completion {
                    probe.fault_hit.store(true, Ordering::Release);
                    while Instant::now() < target.units.t.deadline() {
                        thread::sleep(Duration::from_millis(1));
                    }
                    parent.fence();
                }
            }
            Fault::OwnerDrop => {
                parent.drop_owner();
                probe.fault_hit.store(true, Ordering::Release);
            }
            Fault::StopClone => {
                parent.stop_clone();
                probe.fault_hit.store(true, Ordering::Release);
            }
            Fault::RawStop => {
                parent.raw_stop();
                probe.fault_hit.store(true, Ordering::Release);
            }
            Fault::ParentFenceInjection | Fault::FenceBeforeConsume => {
                parent.fence();
                probe.fault_hit.store(true, Ordering::Release);
            }
            _ => (),
        }
        let busy_gate = if fault == Fault::GateBusy {
            probe.fault_hit.store(true, Ordering::Release);
            Some(target.hold_gate_for_fault()?)
        } else {
            None
        };
        session
            .tx
            .as_ref()
            .unwrap()
            .try_send(Command::Complete(completion))
            .map_err(|_| crate::Error("group_completion_channel"))?;
        if terminal {
            let Reply::TerminalAccepted(accepted) =
                receive_reply(session.rx.as_ref().unwrap(), &target.units, &fence)?
            else {
                return Err(crate::Error("group_terminal_accept_reply"));
            };
            drop(busy_gate);
            parent.handle_terminal_accept(accepted)?;
            probe.accepted.store(true, Ordering::Release);
            drop(session.tx.take());
            let result = session
                .actor
                .take()
                .unwrap()
                .join()
                .map_err(|_| crate::Error("group_actor_panicked"))?;
            probe.joined.store(true, Ordering::Release);
            return result;
        }
        let Reply::Accepted(permit) =
            receive_reply(session.rx.as_ref().unwrap(), &target.units, &fence)?
        else {
            return Err(crate::Error("group_accept_reply"));
        };
        drop(busy_gate);
        if matches!(fault, Fault::LostAcceptReply | Fault::FenceBeforeG2) {
            parent.fence();
            probe.fault_hit.store(true, Ordering::Release);
            drop(permit);
            return Err(crate::Error("group_accept_reply_lost"));
        }
        let mut permit = permit;
        if fault == Fault::ForeignContinuation {
            permit.target = parent.foreign_target_for_fault(&target)?;
            probe.fault_hit.store(true, Ordering::Release);
        }
        let permit = parent.handle_accept(permit)?;
        probe.accepted.store(true, Ordering::Release);
        if fault == Fault::G2ClockRegress {
            target.clock.force(19);
            probe.fault_hit.store(true, Ordering::Release);
        }
        if fault == Fault::G2FreshClock {
            target.clock.force(21);
            probe.fault_hit.store(true, Ordering::Release);
        }
        parent.authorize_continuation_transport(&target)?;
        let units = parent.next_units(&target)?;
        session
            .tx
            .as_ref()
            .unwrap()
            .try_send(Command::Continue(permit, units))
            .map_err(|_| crate::Error("group_continue_channel"))?;
        drop(session.tx.take()); // Explicit terminal drain, never another admission.
        let result = session
            .actor
            .take()
            .unwrap()
            .join()
            .map_err(|_| crate::Error("group_actor_panicked"))?;
        probe.joined.store(true, Ordering::Release);
        result
    })();
    if result.is_err() {
        fence.fence();
    }
    let admission = if probe.terminal_closed.load(Ordering::Acquire) {
        AdmissionTruth::TerminalClosed
    } else {
        AdmissionTruth::NormalFencedBeforeClose
    };
    drop(session);
    let publication = probe.facts.lock().unwrap().clone();
    let qualification = QualificationTruth {
        completion_issued: probe.completion_issued.load(Ordering::Acquire),
        parent_retired: probe.parent_retired.load(Ordering::Acquire),
        actor_read: probe.actor_read.load(Ordering::Acquire),
        consumed: probe.consumed.load(Ordering::Acquire),
        parent_accepted: probe.accepted.load(Ordering::Acquire),
        g2_qualified: probe.g2.load(Ordering::Acquire),
    };
    let custody = CustodyTruth {
        released: probe.released.load(Ordering::Acquire),
        joined: probe.joined.load(Ordering::Acquire),
        teardown_fence: fence.is_fenced(),
        io_entered: probe.io_entered.load(Ordering::Acquire),
        io_fenced_while_owned: probe.io_fenced_while_owned.load(Ordering::Acquire),
        parent_retired: probe.parent_retired.load(Ordering::Acquire),
        phase_closed: !probe.granted.load(Ordering::Acquire)
            || probe.phase_closed.load(Ordering::Acquire),
        drained: probe.drained.load(Ordering::Acquire),
    };
    Ok(Audit {
        probe,
        error: result.err().map(|e| e.code()),
        fenced: admission == AdmissionTruth::NormalFencedBeforeClose,
        admission,
        publication,
        qualification,
        custody,
    })
}

fn actor<F: Factory>(
    factory: F,
    setup: Arc<t::Units>,
    admission: t::NormalAdmission,
    command: mpsc::Receiver<Command>,
    reply: mpsc::SyncSender<Reply>,
    fault: Fault,
    probe: Arc<Probe>,
) -> crate::Result<()> {
    let original_fence = admission.fence_pin();
    require(
        !original_fence.is_fenced()
            && setup
                .t
                .stop()
                .installed_normal_fence()?
                .same(&original_fence),
        "group_actor_original_admission",
    )?;
    let mut state = factory.construct(&setup, probe.clone())?;
    let _actor_fence = ActorFence(admission.fence_pin());
    let clock_owner = ClockOwner::new();
    let clock = clock_owner.pin();
    let fence = admission.fence_pin();
    let terminal = admission.disposition() == t::CompletionDisposition::Terminal;
    let mut host = None;
    let result = (|| -> crate::Result<()> {
        let origin = state.budget.read_origin()?;
        require(
            origin.matches(&state.engine.caller().budget.read_origin()?),
            "group_original_allocator",
        )?;
        for store in &state.stores {
            store.borrow().require_budget(&state.budget)?;
        }
        let root = state.engine.caller().root.clone();
        let mut prefix = (1..=6)
            .map(|r| PinnedFile::capture_limited(root.join(store::path(r)), None, LIMIT))
            .collect::<crate::Result<Vec<_>>>()?;
        prefix.push(PinnedFile::capture_limited(
            state.owner.join("catalog.json"),
            None,
            super::local_checkpoint::OWNER_RECORD_LIMIT,
        )?);
        probe.setup.store(true, Ordering::Release);
        reply
            .try_send(Reply::Ready(clock.clone()))
            .map_err(|_| crate::Error("group_ready_closed"))?;
        let Command::Begin(target, selection) = receive(&command, &setup, &fence)? else {
            return Err(crate::Error("group_begin_expected"));
        };
        require(
            target.plan == state.plan
                && admission.matches_fence(&target.fence)
                && Arc::ptr_eq(&selection.origin(), &target.origin)
                && Arc::ptr_eq(&selection.key(), &target.read_key)
                && Arc::ptr_eq(&target.units.t.stop().flag(), &setup.t.stop().flag()),
            "group_begin_original_parent",
        )?;
        target.scope_check(&fence)?;
        admission.begin_reserve_import()?;
        probe.active_before_verify.store(true, Ordering::Release);
        let group = if terminal {
            target.terminal_import_group()?
        } else {
            Arc::new(GroupKey { _allocated: 1 })
        };
        if terminal {
            host = Some(super::host_import::Host::enroll(
                &mut state.engine,
                &state.selection,
                group.clone(),
                target.clone(),
                super::host_import::HostControls {
                    io: crate::storage::SystemEvidenceIo,
                    fault,
                    probe: probe.clone(),
                    profile: state.io.gate_profile(),
                    callbacks: state.io.gate_callbacks(),
                },
            )?);
        }
        let host_access = host.as_ref().map(super::host_import::Host::access);
        let mut port = ActorPort {
            io: &state.io,
            budget: &state.budget,
            units: &target.units,
            group: group.clone(),
            members: [None, None],
            prefix: &prefix,
            fault,
            probe: probe.clone(),
            fence: fence.clone(),
            normal_control: fault == Fault::NormalRejectedControl,
            host: host.as_mut(),
        };
        let normal_rejected = t::import_members(
            &state.plan,
            &state.input,
            &state.prepared,
            &target,
            &mut state.engine,
            &mut port,
            if fault == Fault::NormalRejectedControl {
                t::ImportFamily::NormalRegression
            } else {
                t::ImportFamily::Successful
            },
            host_access.as_ref(),
        )?;
        if fault == Fault::NormalRejectedControl {
            require(normal_rejected, "group_normal_rejected_control")?;
            probe.facts.lock().unwrap().normal_rejected_members_only = true;
            return Err(crate::Error("group_normal_members_only_control"));
        }
        let [first, second] = port.members;
        let mut members = [
            first.ok_or(crate::Error("group_receipt_missing"))?,
            second.ok_or(crate::Error("group_observation_missing"))?,
        ];
        match fault {
            Fault::MissingMember
            | Fault::DuplicateMember
            | Fault::ReorderedMember
            | Fault::ForeignGroup
            | Fault::ForeignUnit => {
                probe.fault_hit.store(true, Ordering::Release);
                match fault {
                    Fault::ReorderedMember => members.swap(0, 1),
                    Fault::MissingMember => members[1].revision = 0,
                    Fault::DuplicateMember => members[1].record = members[0].record.clone(),
                    Fault::ForeignGroup => members[1].group = Arc::new(GroupKey { _allocated: 2 }),
                    Fault::ForeignUnit => {
                        members[1].units = t::Units::foreign_for_fault(&target.units)?
                    }
                    _ => unreachable!(),
                }
            }
            _ => (),
        }
        let guard = target.units.k.guard(&root)?;
        let mut store_refs = Some(
            state
                .stores
                .iter()
                .map(|s| s.try_borrow().map_err(|_| crate::Error("group_store_busy")))
                .collect::<crate::Result<Vec<_>>>()?,
        );
        let mut frozen = Some(state.budget.freeze_read(&guard)?);
        let inventory = if host.is_some() {
            // Projection must precede the one-way original-read phase transition.
            None
        } else {
            Some({
                let owner_catalog = PinnedFile::capture_limited(
                    state.owner.join("catalog.json"),
                    None,
                    super::local_checkpoint::OWNER_RECORD_LIMIT,
                )?;
                let owner_evidence = PinnedFile::capture_limited(
                    state.owner.join("evidence.json"),
                    None,
                    super::local_checkpoint::OWNER_RECORD_LIMIT,
                )?;
                GroupInventory::Ordinary(Box::new(ReplaceSelection::capture_pinned(
                    &root,
                    &state.owner,
                    owner_catalog.json()?,
                    owner_evidence.json()?,
                    [owner_catalog, owner_evidence],
                )?))
            })
        };
        let ledger = WorkspaceBindingCapture::capture(&root, &state.engine.caller().workspace)?;
        let (k_files, k_bytes) = inventory
            .as_ref()
            .map_or((0, 0), GroupInventory::capture_cost);
        require(
            terminal
                || (k_files == 12
                    && inventory.as_ref().unwrap().identities()?.len() == 16
                    && k_bytes <= 3 * MIB
                    && state.protected_ids.len() <= 64),
            "group_fixed_capture_bound",
        )?;
        let ledger_descriptors = ledger.identities()?.len();
        require(
            ledger_descriptors == 7 && state.stores.is_empty() && state.protected_ids.len() == 13,
            "group_fixed_root_descriptor_profile",
        )?;
        let (_, ledger_bytes) = ledger.cost();
        let fork_cost = selection.cost();
        probe.selected_descriptors.store(
            prefix.len() + 16 + ledger_descriptors + fork_cost.descriptors,
            Ordering::Release,
        );
        probe.captured_bytes.store(
            prefix.iter().map(PinnedFile::captured_bytes).sum::<usize>()
                + k_bytes
                + ledger_bytes
                + fork_cost.retained_file_bytes,
            Ordering::Release,
        );
        drop(guard);
        let query = ProgressQuery {
            contract: CONTRACT.into(),
            authority_id: state.plan.coordination_authority_id.clone(),
            batch_ref: state.plan.batch_ref.clone(),
            now_unix_ms: clock.sample()?,
            max_age_ms: if matches!(fault, Fault::G2FreshClock | Fault::G2ClockRegress) {
                10
            } else {
                state.plan.limits.batch_ms
            },
        };
        let (proof, first, material) = if let Some(host) = host.as_ref() {
            host.projection(&state.engine, &query)
        } else {
            state
                .engine
                .controller_composer_reserve_imported_projection_observed(&query, &target.units.k)
        }
        .map_err(uncertain)?;
        let inventory = match inventory {
            Some(inventory) => inventory,
            None => GroupInventory::Host(Box::new(
                host.as_ref().unwrap().read_capture(&state.engine)?,
            )),
        };
        if terminal {
            let (files, bytes) = inventory.capture_cost();
            probe.selected_descriptors.store(
                prefix.len() + files + ledger_descriptors + fork_cost.descriptors,
                Ordering::Release,
            );
            probe.captured_bytes.store(
                prefix.iter().map(PinnedFile::captured_bytes).sum::<usize>()
                    + bytes
                    + ledger_bytes
                    + fork_cost.retained_file_bytes,
                Ordering::Release,
            );
        }
        probe.projection_acquired.store(true, Ordering::Release);
        let caller = state.engine.caller();
        let phase = Arc::new(Phase {
            live: AtomicBool::new(true),
            parent_retired: AtomicBool::new(false),
            consumed: AtomicBool::new(false),
            target: target.clone(),
        });
        let mut phase_close = PhaseClose {
            phase: phase.clone(),
            fence: fence.clone(),
            armed: true,
            probe: probe.clone(),
        };
        let domain = match &inventory {
            GroupInventory::Host(read) => read.admit(&origin)?,
            GroupInventory::Ordinary(_) => caller.domain.admit()?,
        };
        let capsule = Capsule {
            binding: GroupCheckpointBinding {
                group: group.clone(),
                target: target.clone(),
                members,
                origin,
            },
            proof,
            first,
            material,
            last: Cell::new(query.now_unix_ms),
            query,
            root: root.clone(),
            identity: caller.root_identity.clone(),
            workspace: caller.workspace.clone(),
            authority: caller.authority.clone(),
            batches: caller.batches.clone(),
            directory: caller
                .journal_directory
                .as_ref()
                .ok_or(crate::Error("group_directory"))?
                .clone(),
            domain,
            registry: state.registry.revocation(),
            inventory,
            ledger,
            view: frozen.as_ref().unwrap().read_view(),
            phase: phase.clone(),
            probe: probe.clone(),
            protected_ids: state.protected_ids.clone(),
        };
        let guard = target.units.k.guard(&root)?;
        capsule.pre_publish()?;
        capsule.validate(&guard)?;
        drop(guard);
        reply
            .try_send(Reply::Capsule(Box::new(capsule)))
            .map_err(|_| crate::Error("group_capsule_closed"))?;
        probe.granted.store(true, Ordering::Release);
        let mut retired_prefix = Some(prefix);
        let retirement_received = Cell::new(false);
        // Actual Ref/store borrows live OUTSIDE the catch. Unwind revokes before
        // any drain and cannot release backing while the parent holds its capsule.
        let granted =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| -> crate::Result<()> {
                if fault == Fault::ActorPanic {
                    fence.fence();
                    phase.live.store(false, Ordering::Release);
                    probe.panic_revoked.store(true, Ordering::Release);
                    probe.phase_closed.store(true, Ordering::Release);
                    probe.fault_hit.store(true, Ordering::Release);
                    panic!("controlled group actor unwind");
                }
                let completion = loop {
                    if target.units.check().is_err() {
                        fence.fence();
                        phase.live.store(false, Ordering::Release);
                    }
                    match command.recv_timeout(Duration::from_millis(5)) {
                        Ok(Command::Complete(v)) => {
                            retirement_received.set(true);
                            break v;
                        }
                        Ok(_) => {
                            fence.fence();
                            return Err(crate::Error("group_busy"));
                        }
                        Err(mpsc::RecvTimeoutError::Timeout) => (),
                        Err(_) => {
                            fence.fence();
                            return Err(crate::Error("group_parent_retired_without_completion"));
                        }
                    }
                };
                let capsule = completion.returned.0;
                let token = completion
                    .completion
                    .ok_or(crate::Error("group_completion_missing"))?;
                token.check(&group, &target)?;
                if fault == Fault::ForeignClock {
                    let foreign = ClockOwner::new();
                    probe.fault_hit.store(true, Ordering::Release);
                    target.advance_clock(&foreign.pin(), clock.sample()?)?;
                }
                if fault == Fault::ForeignCompletion {
                    probe.fault_hit.store(true, Ordering::Release);
                    token.check(&Arc::new(GroupKey { _allocated: 2 }), &target)?;
                }
                if fault == Fault::EarlyRetirement {
                    phase.parent_retired.store(false, Ordering::Release);
                    probe.fault_hit.store(true, Ordering::Release);
                }
                require(
                    phase.parent_retired.load(Ordering::Acquire),
                    "group_parent_aliases",
                )?;
                if !terminal && fault == Fault::ClockRegress {
                    clock.force(capsule.last.get().saturating_sub(1));
                    probe.fault_hit.store(true, Ordering::Release);
                }
                if !terminal && fault == Fault::ClockExpired {
                    clock.force(capsule.material.valid_through.saturating_add(1));
                    probe.fault_hit.store(true, Ordering::Release);
                }
                if matches!(
                    fault,
                    Fault::ForkLogInode | Fault::ForkLogPrefix | Fault::ExtraTFrame
                ) {
                    target.tamper_log_for_fault(&root, fault)?;
                    probe.fault_hit.store(true, Ordering::Release);
                }
                let guard = target.units.t.guard(selection.root())?;
                let foreign_checkpoint;
                let expected = if fault == Fault::ForeignCheckpoint {
                    foreign_checkpoint = ExpectedCheckpoint {
                        stage_ref: token.expected().confirm_ref.clone(),
                        confirm_ref: token.expected().stage_ref.clone(),
                        checkpoint_ref: token.expected().checkpoint_ref.clone(),
                        request_ref: token.expected().request_ref.clone(),
                    };
                    probe.fault_hit.store(true, Ordering::Release);
                    &foreign_checkpoint
                } else {
                    token.expected()
                };
                let observation = {
                    probe.actor_read_started.store(true, Ordering::Release);
                    selection.validate_expected_checkpoint(&guard, &target.units.t, expected)?
                };
                probe
                    .selected_descriptors
                    .fetch_add(observation.cost().descriptors, Ordering::AcqRel);
                probe
                    .captured_bytes
                    .fetch_add(observation.cost().retained_file_bytes, Ordering::AcqRel);
                probe.actor_read.store(true, Ordering::Release);
                if fault == Fault::KDrift {
                    use std::os::unix::fs::FileExt;
                    std::fs::OpenOptions::new()
                        .write(true)
                        .open(root.join(store::path(1)))?
                        .write_all_at(b"X", 0)?;
                    probe.fault_hit.store(true, Ordering::Release);
                }
                capsule.check_checkpoint(&observation.checkpoint)?;
                observation.revalidate(&selection, &guard, &target.units.t)?;
                capsule.validate(&guard)?;
                drop(guard);
                let retired_t = selection.retire(observation);
                retired_t.check_binding()?;
                probe.retired_binding_checked.store(true, Ordering::Release);
                if terminal && matches!(fault, Fault::ClockRegress | Fault::ClockExpired) {
                    clock.force(if fault == Fault::ClockRegress {
                        capsule.last.get().saturating_sub(1)
                    } else {
                        capsule.material.valid_through.saturating_add(1)
                    });
                    probe.fault_hit.store(true, Ordering::Release);
                }
                if fault == Fault::GatePoison {
                    target.poison_gate_for_fault();
                    probe.fault_hit.store(true, Ordering::Release);
                }
                probe.gate_try_reached.store(true, Ordering::Release);
                let gate_guard = target.try_open()?;
                capsule.cut()?;
                token.check(&group, &target)?;
                require(
                    !phase.consumed.swap(true, Ordering::AcqRel),
                    "group_completion_replay",
                )?;
                phase.live.store(false, Ordering::Release);
                probe.phase_closed.store(true, Ordering::Release);
                drop(frozen.take());
                drop(store_refs.take());
                admission.complete_reserve_import()?;
                phase_close.armed = false;
                drop(gate_guard);
                probe.consumed.store(true, Ordering::Release);
                if terminal {
                    // No ContinuationPermit is ever constructed on this branch.
                    reply
                        .try_send(Reply::TerminalAccepted(TerminalAcceptance {
                            group: group.clone(),
                            target: target.clone(),
                            floor: target.clock_floor(),
                        }))
                        .map_err(|_| crate::Error("group_terminal_accept_lost"))?;
                    probe.terminal_closed.store(true, Ordering::Release);
                    drop(token);
                    drop(capsule);
                    drop(retired_t);
                    return Ok(());
                }
                if fault == Fault::ReplayCompletion {
                    probe.fault_hit.store(true, Ordering::Release);
                    require(
                        !phase.consumed.swap(true, Ordering::AcqRel),
                        "group_completion_replay",
                    )?;
                }
                if fault == Fault::FenceAfterConsume {
                    probe.fault_hit.store(true, Ordering::Release);
                    fence.fence();
                }
                reply
                    .try_send(Reply::Accepted(ContinuationPermit {
                        group: group.clone(),
                        target: target.clone(),
                        fence: fence.clone(),
                        armed: true,
                        floor: target.clock_floor(),
                    }))
                    .map_err(|_| crate::Error("group_accept_lost"))?;
                // Park all G1 FD/drop custody. Never revalidate the expired G1 unit in G2.
                let continuation = command
                    .recv()
                    .map_err(|_| crate::Error("group_continuation_lost"))?;
                let Command::Continue(mut permit, units) = continuation else {
                    return Err(crate::Error("group_continue_expected"));
                };
                require(
                    Arc::ptr_eq(&permit.group, &group)
                        && Arc::ptr_eq(&permit.target, &target)
                        && !fence.is_fenced()
                        && !Arc::ptr_eq(&units.t, &target.units.t)
                        && Arc::ptr_eq(&units.t.stop().flag(), &target.units.t.stop().flag())
                        && units.t.stop().installed_normal_fence()?.same(&fence)
                        && state.registry.revocation().live()
                        && state.budget.read_origin()?.matches(&capsule.binding.origin),
                    "group_continuation_identity",
                )?;
                // Consume without running the refusal Drop hook; fields have no resource Drop.
                admission.begin_verify_declare()?;
                permit.armed = false;
                units.check()?;
                target.scope_check(&fence)?;
                let now = clock.sample()?;
                target.advance_clock(&clock, now)?;
                target.pure_owner(now)?;
                state.declare.at_unix_ms = now;
                if fault == Fault::ExistingG2Key {
                    let prior = state
                        .engine
                        .controller_apply_with(&encode(&state.declare)?, &units.k, &state.io)
                        .map_err(uncertain)?;
                    probe.facts.lock().unwrap().g2.report = Some(prior.clone());
                    let (_, bytes, witness_bytes) = qualified(
                        &state.engine,
                        &state.io,
                        &state.budget,
                        &units.k,
                        &prior,
                        12,
                        &state.declare.request_id,
                    )?;
                    let guard = WorkspaceGuard::existing(&root, Duration::ZERO)?;
                    let after = accounting(&state.budget, &guard)?;
                    drop(guard);
                    {
                        let mut facts = probe.facts.lock().unwrap();
                        facts.g2.attempted = true;
                        facts.g2.witness = true;
                        facts.g2.pair_bytes = bytes;
                        facts.g2.witness_bytes = witness_bytes;
                        facts.g2.after = Some(after);
                    }
                    let replay = state
                        .engine
                        .controller_apply_with(&encode(&state.declare)?, &units.k, &state.io)
                        .map_err(uncertain)?;
                    require(
                        replay.receipt == prior.receipt && replay.durability == prior.durability,
                        "group_direct_replay_control",
                    )?;
                    probe.fault_hit.store(true, Ordering::Release);
                }
                let guard = units.k.guard(&root)?;
                let history = store::load_with_budget(state.engine.caller(), Some(&units.k))
                    .map_err(uncertain)?;
                require(
                    history.frames == 10
                        && history.pending.is_none()
                        && !history.entries.contains_key(&state.declare.request_id)
                        && store::inventory(state.engine.caller(), &guard, &history)
                            .map_err(uncertain)?
                            .is_empty(),
                    "group_g2_fresh_only",
                )?;
                let before = accounting(&state.budget, &guard)?;
                {
                    let mut facts = probe.facts.lock().unwrap();
                    facts.g2.attempted = true;
                    facts.g2.before = Some(before);
                }
                drop(history);
                drop(guard);
                require(!fence.is_fenced(), "group_g2_fenced")?;
                let report = state
                    .engine
                    .controller_apply_with(&encode(&state.declare)?, &units.k, &state.io)
                    .map_err(uncertain)?;
                probe.facts.lock().unwrap().g2.report = Some(report.clone());
                let guard = WorkspaceGuard::existing(&root, Duration::ZERO)?;
                probe.facts.lock().unwrap().g2.after = Some(accounting(&state.budget, &guard)?);
                drop(guard);
                let (_, bytes, witness_bytes) = qualified(
                    &state.engine,
                    &state.io,
                    &state.budget,
                    &units.k,
                    &report,
                    12,
                    &state.declare.request_id,
                )?;
                {
                    let mut facts = probe.facts.lock().unwrap();
                    facts.g2.witness = true;
                    facts.g2.pair_bytes = bytes;
                    facts.g2.witness_bytes = witness_bytes;
                }
                if fault == Fault::G2AfterCommit {
                    clock.force(target.clock_floor().saturating_sub(1));
                    probe.fault_hit.store(true, Ordering::Release);
                }
                for pin in retired_prefix.as_ref().unwrap() {
                    pin.check()?;
                }
                let final_domain = state.engine.caller().domain.admit()?;
                // Retire the parked G1 archives BEFORE G2's last sample. The
                // original scope backing remains owned until the separate drain.
                drop(token);
                drop(capsule);
                drop(retired_t);
                drop(retired_prefix.take());
                // All canonical reads, ownership saves and FD retirement precede this cut.
                let g2_gate = target.try_open()?;
                let final_now = clock.sample()?;
                units.check()?;
                target.advance_clock(&clock, final_now)?;
                target.pure_owner(final_now)?;
                require(
                    state.registry.revocation().live() && !fence.is_fenced(),
                    "group_g2_final_pins",
                )?;
                final_domain.check()?;
                admission.finish_verify_declare()?;
                drop(g2_gate);
                probe.g2.store(true, Ordering::Release);
                probe.terminal_closed.store(true, Ordering::Release);
                Ok(())
            }));
        let result = match granted {
            Ok(result) => result,
            Err(_) => Err(crate::Error("group_actor_unwind")),
        };
        if result.is_err() {
            fence.fence();
            phase.live.store(false, Ordering::Release);
            probe.phase_closed.store(true, Ordering::Release);
            if probe.panic_revoked.load(Ordering::Acquire) {
                let _ = reply.send(Reply::PanicRevoked);
            }
            if !retirement_received.get() {
                loop {
                    match command.recv() {
                        Ok(Command::Complete(returned)) => {
                            drop(returned);
                            break;
                        }
                        Ok(_) => fence.fence(),
                        Err(_) => break,
                    }
                }
            }
        }
        result
    })();
    if let Err(error) = &result {
        fence.fence();
        if let Ok(guard) = WorkspaceGuard::existing(&state.engine.caller().root, Duration::ZERO) {
            probe.facts.lock().unwrap().after_error = accounting(&state.budget, &guard).ok();
        }
        let _ = reply.try_send(Reply::Failed(error.code()));
        // Fencing admission is not read-issuer destruction or resource retirement.
        // Only the coordinator's retired-channel teardown drains original custody.
    }
    if let Some(host) = &host {
        let mut data = host.audit();
        data.actor_error_code = result.as_ref().err().map(|e| e.code().to_owned());
        probe.facts.lock().unwrap().host = Some(data);
    }
    while command.recv().is_ok() {
        fence.fence();
    }
    probe.drained.store(true, Ordering::Release);
    drop(state);
    drop(clock_owner);
    probe.released.store(true, Ordering::Release);
    result
}
