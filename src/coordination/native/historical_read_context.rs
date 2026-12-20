//! PRIVATE C1: same-process, owned historical-lineage reads only. No operational
//! proxy/RPC, CurrentEffect, native invocation, write/recovery or settlement API.
//! Actor backing and ALL mutable/drop-capable users remain on the owning thread.
//! The capsule transfers original FDs/pins/unit and an actual frozen-budget view,
//! never a Caller, allocator Rc, guard, actor borrow, or reconstructed issuer.
use super::{
    authority_domain::AssociationPin, controller::*, directory::EnrolledJournalDirectory,
    replace_inventory_verifier as independent, store, trust::*, types::*, *,
};
use crate::{
    native_delivery::wire::Workspace,
    native_profile::FileIdentity,
    native_sources::artifacts::{
        ArtifactBudget, ArtifactStore, BudgetInventory, BudgetReadOrigin, QualifiedBudgetReadView,
    },
    storage::WorkspaceGuard,
};
use serde_json::{Value, json};
use std::{
    cell::{Cell, RefCell},
    fs::{self, File, OpenOptions},
    os::unix::fs::{FileExt, MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

/// Controlled C1 QA measurement, not a latency assertion or deadline adjustment.
pub(super) struct ControlledUnitTiming {
    kind: &'static str,
    request: String,
    started: Instant,
}
impl ControlledUnitTiming {
    pub(super) fn start(kind: &'static str, request: &str) -> Self {
        Self {
            kind,
            request: request.to_owned(),
            started: Instant::now(),
        }
    }
}
impl Drop for ControlledUnitTiming {
    fn drop(&mut self) {
        use std::io::Write;
        // Measurements must not replace a correctness result or panic in unwind.
        let _ = writeln!(
            std::io::stderr().lock(),
            "C1_CONTROLLED_UNIT kind={} request={} elapsed_ms={} unwinding={}",
            self.kind,
            self.request,
            self.started.elapsed().as_millis(),
            thread::panicking(),
        );
    }
}

const MAX_BYTES: usize = 64 * MIB;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Purpose {
    HistoricalLineage,
}
/// Original read authority created BEFORE installing the actual actor Host.
/// Pins share this original state; there is no late copy of an actor Rc Boolean.
struct AuthorityState {
    live: AtomicBool,
    clock: std::sync::atomic::AtomicU64,
}
pub(super) struct ReadAuthorityOwner(Arc<AuthorityState>);
pub(super) struct ReadAuthorityPin(Arc<AuthorityState>);
impl ReadAuthorityOwner {
    pub(super) fn original() -> Self {
        Self(Arc::new(AuthorityState {
            live: AtomicBool::new(true),
            clock: std::sync::atomic::AtomicU64::new(10),
        }))
    }
    pub(super) fn pin(&self) -> ReadAuthorityPin {
        ReadAuthorityPin(self.0.clone())
    }
    fn revoke(&self) {
        self.0.live.store(false, Ordering::Release);
    }
}
impl Drop for ReadAuthorityOwner {
    fn drop(&mut self) {
        self.revoke();
    }
}
impl ReadAuthorityPin {
    pub(super) fn check(&self) -> crate::Result<()> {
        require(
            self.0.live.load(Ordering::Acquire),
            "c1_read_authority_retired",
        )
    }
    fn sample(&self) -> crate::Result<u64> {
        self.check()?;
        let now = self.0.clock.load(Ordering::Acquire);
        require(now <= SAFE, "c1_clock")?;
        Ok(now)
    }
    fn matches(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

pub(super) struct PinnedFile {
    file: File,
    path: PathBuf,
    bytes: Vec<u8>,
    stamp: Vec<i128>,
}
fn stamp(file: &File) -> crate::Result<Vec<i128>> {
    let m = file.metadata()?;
    Ok(metadata_stamp(&m))
}
fn metadata_stamp(m: &fs::Metadata) -> Vec<i128> {
    vec![
        m.dev() as i128,
        m.ino() as i128,
        m.mode() as i128,
        m.uid() as i128,
        m.gid() as i128,
        m.nlink() as i128,
        m.len() as i128,
        m.mtime() as i128,
        m.mtime_nsec() as i128,
        m.ctime() as i128,
        m.ctime_nsec() as i128,
    ]
}
impl PinnedFile {
    pub(super) fn capture(path: PathBuf, expected: Option<&Value>) -> crate::Result<Self> {
        Self::capture_with_limit(path, expected, MAX_BYTES, false)
    }
    pub(super) fn capture_limited(
        path: PathBuf,
        expected: Option<&Value>,
        limit: usize,
    ) -> crate::Result<Self> {
        Self::capture_with_limit(path, expected, limit, true)
    }
    fn capture_with_limit(
        path: PathBuf,
        expected: Option<&Value>,
        limit: usize,
        first_metadata: bool,
    ) -> crate::Result<Self> {
        require(limit > 0 && limit <= MAX_BYTES, "c1_selected_file_policy")?;
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
            .open(&path)?;
        let meta = file.metadata()?;
        require(
            meta.is_file() && meta.nlink() == 1 && meta.len() <= limit as u64,
            "c1_selected_file_policy",
        )?;
        if let Some(leaf) = expected {
            require(
                leaf["identity"]
                    == json!({"device":meta.dev().to_string(),"inode":meta.ino().to_string()}),
                "c1_selected_file_identity",
            )?;
        }
        let mut bytes = vec![0; meta.len() as usize];
        file.read_exact_at(&mut bytes, 0)?;
        let pin = Self {
            // Preserve legacy capture's sampling; bounded owner inputs bind the
            // checked metadata from BEFORE their first read/allocation instead.
            stamp: if first_metadata {
                metadata_stamp(&meta)
            } else {
                stamp(&file)?
            },
            file,
            path,
            bytes,
        };
        pin.check()?;
        Ok(pin)
    }
    pub(super) fn check(&self) -> crate::Result<()> {
        let at = fs::symlink_metadata(&self.path)?;
        let held = self.file.metadata()?;
        require(
            at.is_file()
                && !at.file_type().is_symlink()
                && (at.dev(), at.ino()) == (held.dev(), held.ino())
                && at.uid() == held.uid()
                && at.mode() == held.mode()
                && at.nlink() == held.nlink()
                && stamp(&self.file)? == self.stamp,
            "c1_selected_file_drift",
        )?;
        let mut bytes = vec![0; self.bytes.len()];
        self.file.read_exact_at(&mut bytes, 0)?;
        require(bytes == self.bytes, "c1_selected_file_drift")
    }
    pub(super) fn identity(&self) -> crate::Result<(u64, u64)> {
        let m = self.file.metadata()?;
        Ok((m.dev(), m.ino()))
    }
    pub(super) fn captured_bytes(&self) -> usize {
        self.bytes.len()
    }
    pub(super) fn json(&self) -> crate::Result<Value> {
        self.check()?;
        crate::native_delivery::parse_json(&self.bytes)
    }
}
/// Original Replace owner records + original file custody; never append adoption.
pub(super) struct ReplaceSelection {
    root: PathBuf,
    catalog: Value,
    evidence: Value,
    files: Vec<PinnedFile>,
    directories: Vec<(PathBuf, File, FileIdentity)>,
}
impl ReplaceSelection {
    pub(super) fn capture(
        root: &Path,
        owner_directory: &Path,
        catalog: Value,
        evidence: Value,
    ) -> crate::Result<Self> {
        Self::capture_inner(root, owner_directory, catalog, evidence, None)
    }
    /// Move FIRST-consumption owner pins; never reopen and adopt matching JSON.
    pub(super) fn capture_pinned(
        root: &Path,
        owner_directory: &Path,
        catalog: Value,
        evidence: Value,
        owners: [PinnedFile; 2],
    ) -> crate::Result<Self> {
        Self::capture_inner(root, owner_directory, catalog, evidence, Some(owners))
    }
    fn capture_inner(
        root: &Path,
        owner_directory: &Path,
        catalog: Value,
        evidence: Value,
        owners: Option<[PinnedFile; 2]>,
    ) -> crate::Result<Self> {
        require(
            catalog["witness_backend"]["mode"] == "replace",
            "c1_inventory_unsupported",
        )?;
        require(
            evidence["unpublished_holds"]
                .as_array()
                .is_some_and(Vec::is_empty)
                && evidence["temps"].as_array().is_some_and(Vec::is_empty)
                && evidence["frames"]
                    .as_array()
                    .is_some_and(|f| f.iter().all(|f| f["durable"] == true)),
            "c1_pending_cleanup",
        )?;
        let mut files = match owners {
            Some(pins) => {
                require(
                    pins[0].path == owner_directory.join("catalog.json")
                        && pins[1].path == owner_directory.join("evidence.json"),
                    "c1_owner_records_changed",
                )?;
                for pin in &pins {
                    pin.check()?;
                }
                Vec::from(pins)
            }
            None => vec![
                PinnedFile::capture(owner_directory.join("catalog.json"), None)?,
                PinnedFile::capture(owner_directory.join("evidence.json"), None)?,
            ],
        };
        require(
            crate::native_delivery::parse_json(&files[0].bytes)? == catalog
                && crate::native_delivery::parse_json(&files[1].bytes)? == evidence,
            "c1_owner_records_changed",
        )?;
        let mut directories = Vec::new();
        for path in [
            root.to_owned(),
            root.join("state"),
            root.join("state/coordination-native-v1"),
            owner_directory.to_owned(),
        ] {
            let file = OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
                .open(&path)?;
            let m = file.metadata()?;
            directories.push((
                path,
                file,
                FileIdentity {
                    device: m.dev().to_string(),
                    inode: m.ino().to_string(),
                },
            ));
        }
        let mut leaves = Vec::new();
        for entry in evidence["frames"]
            .as_array()
            .ok_or(crate::Error("owner_frames"))?
        {
            leaves.push(&entry["leaf"]);
        }
        for entry in catalog["artifacts"]
            .as_array()
            .ok_or(crate::Error("owner_artifacts"))?
        {
            leaves.push(entry);
        }
        if let Some(raw) = evidence["raw_publications"].as_array() {
            for entry in raw {
                leaves.push(&entry["leaf"]);
            }
        }
        if !evidence["raw_publication"].is_null() {
            leaves.push(&evidence["raw_publication"]["leaf"]);
        }
        let mut total = files.iter().map(|f| f.bytes.len()).sum::<usize>();
        for leaf in leaves {
            let relative = Path::new(
                leaf["relative"]
                    .as_str()
                    .ok_or(crate::Error("owner_path"))?,
            );
            require(
                relative
                    .components()
                    .all(|c| matches!(c, std::path::Component::Normal(_))),
                "owner_path",
            )?;
            let parent = root
                .join(relative)
                .parent()
                .ok_or(crate::Error("owner_path"))?
                .to_owned();
            if !directories.iter().any(|(path, _, _)| *path == parent) {
                let fd = OpenOptions::new()
                    .read(true)
                    .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
                    .open(&parent)?;
                let m = fd.metadata()?;
                directories.push((
                    parent,
                    fd,
                    FileIdentity {
                        device: m.dev().to_string(),
                        inode: m.ino().to_string(),
                    },
                ));
            }
            let pin = PinnedFile::capture(root.join(relative), Some(leaf))?;
            require(
                pin.bytes.len() as u64 == leaf["bytes"]
                    && codec::bytes_hash(&pin.bytes) == leaf["sha256"],
                "owner_bytes_changed",
            )?;
            total = total
                .checked_add(pin.bytes.len())
                .ok_or(crate::Error("c1_resource_bound"))?;
            require(
                total <= MAX_BYTES && files.len() < 1024,
                "c1_resource_bound",
            )?;
            files.push(pin);
        }
        let selected = Self {
            root: root.to_owned(),
            catalog,
            evidence,
            files,
            directories,
        };
        selected.check()?;
        Ok(selected)
    }
    pub(super) fn check(&self) -> crate::Result<()> {
        for (path, file, id) in &self.directories {
            let at = fs::symlink_metadata(path)?;
            let held = file.metadata()?;
            require(
                at.is_dir()
                    && !at.file_type().is_symlink()
                    && at.dev().to_string() == id.device
                    && at.ino().to_string() == id.inode
                    && (held.dev(), held.ino()) == (at.dev(), at.ino())
                    && at.uid() == held.uid()
                    && at.mode() == held.mode(),
                "c1_directory_drift",
            )?;
        }
        for file in &self.files {
            file.check()?;
        }
        Ok(())
    }
    pub(super) fn verify(
        &self,
        r: &InventoryRequirement<'_>,
        a: BudgetInventory,
    ) -> crate::Result<Vec<u64>> {
        self.check()?;
        independent::verify(&self.root, &self.catalog, &self.evidence, r, a)
    }
    pub(super) fn identities(&self) -> crate::Result<Vec<(u64, u64)>> {
        let mut ids = self
            .files
            .iter()
            .map(PinnedFile::identity)
            .collect::<crate::Result<Vec<_>>>()?;
        for (_, file, _) in &self.directories {
            let m = file.metadata()?;
            ids.push((m.dev(), m.ino()));
        }
        Ok(ids)
    }
    pub(super) fn capture_cost(&self) -> (usize, usize) {
        (
            self.files.len(),
            self.files.iter().map(PinnedFile::captured_bytes).sum(),
        )
    }
}

/// Closed actor backing contract, implemented only by the owned controlled
/// fixture. No backing reference, mutable allocator, or Rc crosses to a reader.
pub(super) trait ActorBacking {
    fn caller(&self) -> &TrustedCoordinationCaller;
    fn budget(&self) -> &ArtifactBudget;
    fn stores(&self) -> &[Rc<RefCell<ArtifactStore>>];
    fn pending_cleanup(&self) -> bool;
    fn read_authority(&self) -> &ReadAuthorityPin;
    fn original_inventory(&self, guard: &WorkspaceGuard) -> crate::Result<ReplaceSelection>;
    fn ready_history(
        &self,
        scope: LinkedSelectionScope,
        guard: &WorkspaceGuard,
        unit: &EffectBudget,
    ) -> NativeResult<LinkedSelectionProof>;
    fn drop_resource(&self, operation: WriterOperation) -> crate::Result<()>;
    fn prepare_d1(
        &mut self,
        unit: &EffectBudget,
        plan: ReuseWritePlan,
    ) -> crate::Result<WriteAudit>;
    fn write_status(&self) -> WriteStatus;
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ReuseWritePlan {
    Write,
    FailConfirmSync,
    WitnessCollision,
    StopAfterPair,
    PanicAfterCheckpoint,
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct WriteStatus {
    pub confirm_sync_failed: bool,
    pub pair_committed: bool,
    pub checkpoint_started: bool,
    pub checkpoint_saved: bool,
}
#[derive(Debug)]
pub(super) struct WriteAudit {
    pub revision: u64,
    pub request: ExactRef,
    pub inventory: BudgetInventory,
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum ReuseStage {
    A,
    Write,
    B,
    Done,
}
struct ReuseBinding {
    unit: Arc<EffectBudget>,
    origin: BudgetReadOrigin,
    domain: Arc<AssociationPin>,
    scope_sha256: String,
    stage: Cell<ReuseStage>,
}
struct RetiredRead {
    completion: Completion,
    // Actor-owned negative-control view only: no reader FD/guard/proof survives.
    // Dropping its actual freeze invalidates it before any writer can run.
    view: QualifiedBudgetReadView,
}
#[derive(Clone, Copy, Debug)]
pub(super) enum WriterOperation {
    KMutation,
    Accounting,
    Store,
    UnrelatedStore,
    DropReservation,
    DropPool,
    DropCharge,
    DropStoreAlias,
    DropCaller,
    DropOwner,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ActorMode {
    Ready,
    Frozen,
    Fenced,
}
struct PhaseKey {
    _allocated: u8,
}
struct Phase {
    key: Arc<PhaseKey>,
    purpose: Purpose,
    scope_sha256: String,
    unit: Arc<EffectBudget>,
    origin: BudgetReadOrigin,
    authority: ReadAuthorityPin,
    revoked: AtomicBool,
    reader_retired: AtomicBool,
    consumed: AtomicBool,
}
impl Phase {
    fn retire(&self) {
        self.revoked.store(true, Ordering::Release);
    }
    fn revoke(&self) {
        self.retire();
        self.authority.0.live.store(false, Ordering::Release);
    }
    fn check(&self) -> crate::Result<()> {
        require(!self.revoked.load(Ordering::Acquire), "c1_phase_retired")?;
        self.authority.check()?;
        self.unit.check()
    }
}
/// Owned and Send by construction; static assertions and real spawn are in the
/// source proof manifest. No actor-local borrow/guard/Caller/budget Rc is present.
struct ReadCapsule {
    root: PathBuf,
    identity: FileIdentity,
    workspace: Workspace,
    authority: String,
    batches: Vec<SelectedBatchAuthority>,
    directory: Arc<EnrolledJournalDirectory>,
    domain: Arc<AssociationPin>,
    inventory: ReplaceSelection,
    view: QualifiedBudgetReadView,
    phase: Arc<Phase>,
    scope: LinkedSelectionScope,
    origin: BudgetReadOrigin,
    unit: Arc<EffectBudget>,
}
struct HistoricalReadContext {
    capsule: ReadCapsule,
}
impl HistoricalReadSource for HistoricalReadContext {
    fn read_binding(&self) -> NativeReadBinding<'_> {
        let c = &self.capsule;
        NativeReadBinding {
            root: &c.root,
            root_identity: &c.identity,
            workspace: &c.workspace,
            authority: &c.authority,
            batches: &c.batches,
            directory: Some(&c.directory),
        }
    }
    fn admit(&self, budget: &EffectBudget) -> NativeResult<Arc<AssociationPin>> {
        self.check_unit(budget).map_err(uncertain)?;
        self.capsule.domain.admit().map_err(uncertain)?;
        self.capsule.domain.check().map_err(uncertain)?;
        Ok(self.capsule.domain.clone())
    }
    fn authorize_read(&self) -> crate::Result<()> {
        self.capsule.phase.check()?;
        self.capsule
            .domain
            .callback(|| self.capsule.phase.authority.check())
    }
    fn validate_binding(&self, guard: &WorkspaceGuard) -> crate::Result<()> {
        self.capsule.phase.check()?;
        self.read_binding().validate(guard)?;
        self.capsule.inventory.check()
    }
    fn accounting(&self, guard: &WorkspaceGuard) -> crate::Result<BudgetInventory> {
        self.capsule.phase.check()?;
        self.capsule.view.require_origin(&self.capsule.origin)?;
        self.capsule.view.inventory(guard)
    }
    fn inventory(
        &self,
        guard: &WorkspaceGuard,
        history: &store::History,
        budget: &EffectBudget,
    ) -> NativeResult<Vec<u64>> {
        self.check_unit(budget).map_err(uncertain)?;
        let actual = self.accounting(guard).map_err(uncertain)?;
        store::validate_read_inventory(&self.read_binding(), history, actual, |r, a| {
            self.capsule.inventory.verify(r, a)
        })
    }
    fn check_final(&self) -> crate::Result<()> {
        self.capsule.phase.check()?;
        self.capsule
            .view
            .require_origin(&self.capsule.phase.origin)?;
        self.capsule.domain.check()
    }
}
fn uncertain(_: crate::Error) -> Error {
    Error::new(Reason::StorageUncertain)
}
impl HistoricalReadContext {
    fn check_unit(&self, budget: &EffectBudget) -> crate::Result<()> {
        require(
            std::ptr::eq(self.capsule.phase.unit.as_ref(), budget)
                && Arc::ptr_eq(&self.capsule.unit, &self.capsule.phase.unit),
            "c1_unit_substitution",
        )?;
        require(
            self.capsule.phase.purpose == Purpose::HistoricalLineage,
            "c1_purpose",
        )?;
        self.capsule.phase.check()?;
        self.capsule.view.require_origin(&self.capsule.origin)?;
        require(
            self.capsule.origin.matches(&self.capsule.phase.origin),
            "native_sources_budget_read_origin",
        )?;
        require(
            codec::bytes_hash(&encode(&scope_data(&self.capsule.scope))?)
                == self.capsule.phase.scope_sha256,
            "c1_scope_substitution",
        )
    }
}
fn scope_data(s: &LinkedSelectionScope) -> Value {
    json!({"old":s.old_batch_ref,"old_vector":s.old_vector_ref,"new":s.new_batch_ref,"new_vector":s.new_vector_ref,
        "predecessor":s.predecessor,"replacement":s.replacement,"unaffected":s.unaffected.iter().map(|p|json!({
            "role":p.role,"owner":p.owner_ref,"ticket":p.ticket_revision,"scope":p.scope_ref,"profile":p.profile_ref})).collect::<Vec<_>>()})
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct ReadAudit {
    pub revision: u64,
    pub records: Vec<ExactRef>,
    pub tip: Option<ExactRef>,
    pub no_execution: bool,
    pub replacement_revision: u64,
    pub inventory: BudgetInventory,
    pub reader_thread: thread::ThreadId,
    pub sampled: u64,
}
/// One-use internal completion, NOT a DATA audit or a wire/serde constructor.
struct Completion {
    phase: Arc<Phase>,
    key: Arc<PhaseKey>,
}
pub(super) fn capsule_type_properties() {
    fn send<T: Send>() {}
    send::<ReadCapsule>();
    send::<ReadAudit>();
    send::<Completion>();
    trait NotData<A> {
        fn prove() {}
    }
    struct CloneData;
    struct SerializeData;
    struct DeserializeData;
    impl<T: ?Sized> NotData<()> for T {}
    impl<T: Clone> NotData<CloneData> for T {}
    impl<T: ?Sized + serde::Serialize> NotData<SerializeData> for T {}
    impl<T: serde::de::DeserializeOwned> NotData<DeserializeData> for T {}
    let _ = <ReadCapsule as NotData<_>>::prove;
    let _ = <Completion as NotData<_>>::prove;
}
pub(super) enum ReaderPlan {
    Read,
    Pause,
    DropCompletion,
    Error,
    Panic,
    LateCompletion,
    WrongScope,
    WrongRoot,
    WrongWorkspace,
    WrongAuthority,
    WrongOrigin(BudgetReadOrigin),
    WrongUnit(Arc<EffectBudget>),
    RetiredView,
    RetiredPhase,
}
pub(super) struct ReaderSignals {
    ready: mpsc::Receiver<()>,
    resume: mpsc::SyncSender<()>,
}
fn receive_original<T>(
    receiver: &mpsc::Receiver<T>,
    unit: &EffectBudget,
    closed: &'static str,
) -> crate::Result<T> {
    loop {
        unit.check()?;
        match receiver.recv_timeout(
            unit.absolute_deadline()
                .saturating_duration_since(std::time::Instant::now())
                .min(Duration::from_millis(10)),
        ) {
            Ok(value) => {
                unit.check()?;
                return Ok(value);
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => return Err(crate::Error(closed)),
            Err(mpsc::RecvTimeoutError::Timeout) => (),
        }
    }
}
impl ReaderSignals {
    pub(super) fn wait(&self, unit: &EffectBudget) -> crate::Result<()> {
        receive_original(&self.ready, unit, "c1_reader_ready")
    }
    pub(super) fn resume(&self) -> crate::Result<()> {
        self.resume
            .try_send(())
            .map_err(|_| crate::Error("c1_reader_resume"))
    }
}
fn read_scoped(
    mut capsule: ReadCapsule,
    plan: ReaderPlan,
    ready: &mpsc::SyncSender<()>,
    resume: &mpsc::Receiver<()>,
) -> crate::Result<ReadAudit> {
    let panic = matches!(&plan, ReaderPlan::Panic);
    let pause = matches!(&plan, ReaderPlan::Pause | ReaderPlan::Error);
    let error = matches!(&plan, ReaderPlan::Error);
    match plan {
        ReaderPlan::WrongScope => {
            capsule.scope.new_batch_ref = super::reference(Domain::Request, &json!("foreign"))?
        }
        ReaderPlan::WrongRoot => capsule.root = capsule.root.join("foreign"),
        ReaderPlan::WrongWorkspace => capsule.workspace.epoch_id = "foreign".into(),
        ReaderPlan::WrongAuthority => capsule.authority = "foreign".into(),
        ReaderPlan::WrongOrigin(origin) => capsule.origin = origin,
        ReaderPlan::WrongUnit(unit) => capsule.unit = unit,
        _ => (),
    }
    let context = HistoricalReadContext { capsule };
    let c = &context.capsule;
    let budget = c.unit.as_ref();
    context.check_unit(budget)?;
    let guard = budget.guard(&c.root)?;
    let (first, first_observation) =
        linked_historical_observed_guarded(&context, c.scope.clone(), 10, budget, &guard)
            .map_err(|_| crate::Error("c1_historical_read_refused"))?;
    if panic {
        panic!("controlled reader unwind with local guard/proof");
    }
    if pause {
        ready
            .try_send(())
            .map_err(|_| crate::Error("c1_ready_closed"))?;
        budget.check()?;
        receive_original(resume, budget, "c1_resume_closed")?;
    }
    if error {
        return Err(crate::Error("c1_reader_error"));
    }
    // Full canonical second interpretation/reread plus independent ORIGINAL FD
    // inventory. Never substitute a newer coherent snapshot for consumed facts.
    let final_proof = linked_historical_guarded(&context, c.scope.clone(), 10, budget, &guard)
        .map_err(|_| crate::Error("c1_historical_reread_refused"))?;
    require(
        first.controlled_tip() == final_proof.controlled_tip()
            && first.record_refs() == final_proof.record_refs(),
        "c1_lineage_drift",
    )?;
    // Selected-domain admission observes its ORIGINAL descriptor/policy here,
    // before the last clock. Only retained pure checks follow that sample.
    c.domain.admit()?;
    c.inventory.check()?;
    context.read_binding().validate(&guard)?;
    let inventory = context.accounting(&guard)?;
    let replacement = final_proof
        .selection_records()?
        .ok_or(crate::Error("c1_missing_replacement"))?
        .2;
    let mut audit = ReadAudit {
        revision: final_proof.revision(),
        records: final_proof.record_refs().to_vec(),
        tip: final_proof.controlled_tip().clone(),
        no_execution: final_proof.predecessor_no_execution(),
        replacement_revision: replacement,
        inventory,
        reader_thread: thread::current().id(),
        sampled: 0,
    };
    // Compare against the FIRST consumed namespace/bytes, not the second call's
    // otherwise coherent snapshot (which may accept a newly added raw-* dir).
    require(
        store::reread_matches_read(&context.read_binding(), &first_observation, budget)
            .map_err(|_| crate::Error("c1_historical_observation_drift"))?,
        "c1_historical_observation_drift",
    )?;
    // No resource/filesystem observations after this original qualified sample.
    let fresh = c.phase.authority.sample()?;
    budget.check()?;
    context.check_final()?;
    first.check_domain()?;
    final_proof.check_domain()?;
    audit.sampled = fresh;
    drop(final_proof);
    drop(first);
    drop(first_observation);
    drop(guard);
    drop(context);
    Ok(audit)
}
struct ReaderJoin {
    handle: Option<JoinHandle<()>>,
    phase: Arc<Phase>,
}
impl ReaderJoin {
    fn join(&mut self) -> crate::Result<()> {
        self.handle
            .take()
            .unwrap()
            .join()
            .map_err(|_| crate::Error("c1_reader_panicked"))
    }
}
impl Drop for ReaderJoin {
    fn drop(&mut self) {
        if let Some(reader) = self.handle.take() {
            self.phase.revoke();
            let _ = reader.join(); // Never release backing/freeze while reader may act.
        }
    }
}
struct WindowFence<'a> {
    mode: &'a Cell<ActorMode>,
    phase: Arc<Phase>,
    completed: bool,
}
struct ReuseFence<'a> {
    mode: &'a Cell<ActorMode>,
    authority: &'a ReadAuthorityOwner,
    completed: bool,
}
impl Drop for ReuseFence<'_> {
    fn drop(&mut self) {
        if !self.completed {
            self.authority.revoke();
            self.mode.set(ActorMode::Fenced);
        }
    }
}
impl Drop for WindowFence<'_> {
    fn drop(&mut self) {
        if !self.completed {
            self.phase.revoke();
            self.mode.set(ActorMode::Fenced);
        }
    }
}
pub(super) struct ConfinedActor<B: ActorBacking> {
    backing: B,
    authority: ReadAuthorityOwner,
    mode: Cell<ActorMode>,
    reuse: Option<ReuseBinding>,
    retired: Option<RetiredRead>,
    retired_inputs_checked: Cell<bool>,
}
impl<B: ActorBacking> ConfinedActor<B> {
    pub(super) fn new(backing: B, authority: ReadAuthorityOwner) -> Self {
        Self {
            backing,
            authority,
            mode: Cell::new(ActorMode::Ready),
            reuse: None,
            retired: None,
            retired_inputs_checked: Cell::new(false),
        }
    }
    pub(super) fn begin_reuse(
        &mut self,
        scope: &LinkedSelectionScope,
        unit: Arc<EffectBudget>,
    ) -> crate::Result<()> {
        require(self.mode.get() == ActorMode::Ready, "c1_writer_frozen")?;
        require(self.reuse.is_none(), "c1_reuse_already_bound")?;
        unit.check()?;
        self.authority.pin().check()?;
        require(
            self.backing.read_authority().matches(&self.authority.pin()),
            "c1_authority_origin",
        )?;
        self.reuse = Some(ReuseBinding {
            unit,
            origin: self.backing.budget().read_origin()?,
            domain: self.backing.caller().domain.admit()?,
            scope_sha256: codec::bytes_hash(&encode(&scope_data(scope))?),
            stage: Cell::new(ReuseStage::A),
        });
        Ok(())
    }
    fn check_reuse(&self, unit: &Arc<EffectBudget>) -> crate::Result<&ReuseBinding> {
        let reuse = self
            .reuse
            .as_ref()
            .ok_or(crate::Error("c1_reuse_unbound"))?;
        require(Arc::ptr_eq(unit, &reuse.unit), "c1_unit_substitution")?;
        unit.check()?;
        self.authority.pin().check()?;
        require(
            self.backing.read_authority().matches(&self.authority.pin()),
            "c1_authority_origin",
        )?;
        require(
            reuse.origin.matches(&self.backing.budget().read_origin()?),
            "native_sources_budget_read_origin",
        )?;
        let domain = self.backing.caller().domain.admit()?;
        require(reuse.domain.matches(&domain), "c1_domain_substitution")?;
        reuse.domain.check()?;
        unit.check()?;
        Ok(reuse)
    }
    pub(super) fn prepare_d1(
        &mut self,
        unit: Arc<EffectBudget>,
        plan: ReuseWritePlan,
    ) -> crate::Result<WriteAudit> {
        // Reject before touching backing, charges, or any publication interface.
        require(self.mode.get() == ActorMode::Ready, "c1_writer_frozen")?;
        let mut fence = ReuseFence {
            mode: &self.mode,
            authority: &self.authority,
            completed: false,
        };
        self.d1_admission(&unit)?;
        require(!self.backing.pending_cleanup(), "c1_pending_cleanup")?;
        self.mode.set(ActorMode::Frozen);
        let audit = self.backing.prepare_d1(&unit, plan)?;
        require(audit.revision == 20, "c1_reuse_write_revision")?;
        let reuse = self.check_reuse(&unit)?;
        reuse.stage.set(ReuseStage::B);
        self.mode.set(ActorMode::Ready);
        fence.completed = true;
        Ok(audit)
    }
    /// The exact writer's side-effect-free gate, also probed while Rust keeps its
    /// mutable entry structurally unavailable during an outstanding frozen read.
    pub(super) fn d1_admission(&self, unit: &Arc<EffectBudget>) -> crate::Result<()> {
        require(self.mode.get() == ActorMode::Ready, "c1_writer_frozen")?;
        require(
            self.check_reuse(unit)?.stage.get() == ReuseStage::Write,
            "c1_reuse_order",
        )
    }
    /// DATA-only custody inspection, not historical authority or admission.
    pub(super) fn custody_inventory(&self) -> crate::Result<BudgetInventory> {
        let guard = WorkspaceGuard::existing(&self.backing.caller().root, Duration::ZERO)?;
        self.backing.budget().inventory(&guard)
    }
    pub(super) fn write_status(&self) -> WriteStatus {
        self.backing.write_status()
    }
    pub(super) fn retired_inputs_checked(&self) -> bool {
        self.retired_inputs_checked.get()
    }
    pub(super) fn mode(&self) -> ActorMode {
        self.mode.get()
    }
    pub(super) fn control(&self, operation: WriterOperation) -> crate::Result<()> {
        require(self.mode.get() == ActorMode::Ready, "c1_writer_frozen")?;
        require(self.reuse.is_none(), "c1_reuse_control_unsupported")?;
        self.backing.drop_resource(operation)
    }
    pub(super) fn revoke_read(&self) {
        self.authority.revoke();
    }
    pub(super) fn probes(&self) -> crate::Result<()> {
        require(
            self.backing.budget().probe_mutable_borrow().is_err(),
            "c1_budget_not_frozen",
        )?;
        for store in self.backing.stores() {
            require(store.try_borrow_mut().is_err(), "c1_store_not_frozen")?;
        }
        Ok(())
    }
    pub(super) fn read(
        &mut self,
        scope: LinkedSelectionScope,
        unit: Arc<EffectBudget>,
        plan: ReaderPlan,
        during: impl FnOnce(&Self, &ReaderSignals) -> crate::Result<()>,
    ) -> crate::Result<ReadAudit> {
        let _timing = ControlledUnitTiming::start("read", "historical_lineage");
        require(self.mode.get() == ActorMode::Ready, "c1_actor_fenced")?;
        let mut reuse_fence = ReuseFence {
            mode: &self.mode,
            authority: &self.authority,
            completed: self.reuse.is_none(),
        };
        if self.reuse.is_some() {
            let reuse = self.check_reuse(&unit)?;
            require(
                matches!(reuse.stage.get(), ReuseStage::A | ReuseStage::B),
                "c1_reuse_order",
            )?;
            require(
                codec::bytes_hash(&encode(&scope_data(&scope))?) == reuse.scope_sha256,
                "c1_scope_substitution",
            )?;
        }
        require(!self.backing.pending_cleanup(), "c1_pending_cleanup")?;
        unit.check()?;
        if crate::read_fs::observed::settlement_active() {
            return Err(crate::Error("c1_actor_history_refused"));
        }
        let caller = self.backing.caller();
        let guard = unit.guard(&caller.root)?;
        require(
            self.backing.read_authority().matches(&self.authority.pin()),
            "c1_authority_origin",
        )?;
        self.authority.pin().check()?;
        caller.host.authorize_read(&caller.authority)?;
        let inventory = self.backing.original_inventory(&guard)?;
        let ordinary = self
            .backing
            .ready_history(scope.clone(), &guard, &unit)
            .map_err(|_| crate::Error("c1_actor_history_refused"))?;
        require(
            ordinary.revision() > 0 && ordinary.selection_records()?.is_some(),
            "c1_empty_history",
        )?;
        let expected = (
            ordinary.revision(),
            ordinary.record_refs().to_vec(),
            ordinary.controlled_tip().clone(),
            ordinary.predecessor_no_execution(),
            ordinary.selection_records()?.unwrap().2,
        );
        if let Some(reuse) = &self.reuse {
            require(
                expected.0
                    == if reuse.stage.get() == ReuseStage::A {
                        18
                    } else {
                        20
                    },
                "c1_reuse_read_revision",
            )?;
        }
        drop(ordinary);
        let domain = match &self.reuse {
            Some(reuse) => reuse.domain.clone(),
            None => caller.domain.admit()?,
        };
        let directory = caller
            .journal_directory
            .as_ref()
            .ok_or(crate::Error("c1_directory_unsupported"))?
            .clone();
        let origin = self.backing.budget().read_origin()?;
        let phase = Arc::new(Phase {
            key: Arc::new(PhaseKey { _allocated: 0 }),
            purpose: Purpose::HistoricalLineage,
            scope_sha256: codec::bytes_hash(&encode(&scope_data(&scope))?),
            unit: unit.clone(),
            origin,
            authority: self.authority.pin(),
            revoked: AtomicBool::new(false),
            reader_retired: AtomicBool::new(false),
            consumed: AtomicBool::new(false),
        });
        if let Some(old) = &self.retired {
            require(
                old.completion.phase.consumed.load(Ordering::Acquire),
                "c1_old_completion_unconsumed",
            )?;
            require(old.completion.phase.check().is_err(), "c1_old_phase_live")?;
            require(old.view.check().is_err(), "c1_old_view_live")?;
            require(
                self.accept(&phase, &old.completion)
                    .err()
                    .is_some_and(|e| e.code() == "c1_completion_phase"),
                "c1_old_completion_accepted",
            )?;
            self.retired_inputs_checked.set(true);
        }
        let stores = self
            .backing
            .stores()
            .iter()
            .map(|s| s.try_borrow().map_err(|_| crate::Error("c1_store_busy")))
            .collect::<crate::Result<Vec<_>>>()?;
        let frozen = self.backing.budget().freeze_read(&guard)?;
        let retired_view = self
            .reuse
            .as_ref()
            .filter(|reuse| reuse.stage.get() == ReuseStage::A)
            .map(|_| frozen.read_view());
        let capsule_origin = self.backing.budget().read_origin()?;
        let capsule_view = if matches!(&plan, ReaderPlan::RetiredView) {
            self.retired
                .take()
                .ok_or(crate::Error("c1_no_retired_read"))?
                .view
        } else {
            frozen.read_view()
        };
        let capsule_phase = if matches!(&plan, ReaderPlan::RetiredPhase) {
            self.retired
                .as_ref()
                .ok_or(crate::Error("c1_no_retired_read"))?
                .completion
                .phase
                .clone()
        } else {
            phase.clone()
        };
        let capsule = ReadCapsule {
            root: caller.root.clone(),
            identity: caller.root_identity.clone(),
            workspace: caller.workspace.clone(),
            authority: caller.authority.clone(),
            batches: caller.batches.clone(),
            directory,
            domain,
            inventory,
            view: capsule_view,
            phase: capsule_phase,
            scope,
            origin: capsule_origin,
            unit: unit.clone(),
        };
        drop(guard);
        self.mode.set(ActorMode::Frozen);
        let mut fence = WindowFence {
            mode: &self.mode,
            phase: phase.clone(),
            completed: false,
        };
        let (tx, rx) = mpsc::sync_channel(1);
        let (ready_tx, ready_rx) = mpsc::sync_channel(1);
        let (resume_tx, resume_rx) = mpsc::sync_channel(1);
        let reader_phase = phase.clone();
        let handle = thread::spawn(move || {
            let drop_completion = matches!(&plan, ReaderPlan::DropCompletion);
            let late = matches!(&plan, ReaderPlan::LateCompletion);
            // read_scoped owns ALL views/caps/FDs/guards/proofs. They are dropped
            // on success/error BEFORE this scope can mint a completion token.
            let audit = read_scoped(capsule, plan, &ready_tx, &resume_rx);
            reader_phase.reader_retired.store(true, Ordering::Release);
            if drop_completion {
                return;
            }
            if late && audit.is_ok() && reader_phase.check().is_ok() {
                // This witness exists only after a successful canonical audit
                // and lexical retirement of every reader-local resource. The
                // parent holds this gate until the ORIGINAL unit has expired.
                if ready_tx.try_send(()).is_ok() {
                    let _ = resume_rx.recv();
                }
            }
            let completion = if audit.is_ok() && reader_phase.check().is_ok() {
                Some(Completion {
                    phase: reader_phase.clone(),
                    key: reader_phase.key.clone(),
                })
            } else {
                None
            };
            let _ = tx.try_send((audit, completion));
        });
        let mut reader = ReaderJoin {
            handle: Some(handle),
            phase: phase.clone(),
        };
        let signals = ReaderSignals {
            ready: ready_rx,
            resume: resume_tx,
        };
        let operation = (|| {
            during(self, &signals)?;
            let (audit, completion) = receive_original(&rx, &unit, "c1_completion_missing")?;
            let audit = audit?;
            require(
                (
                    audit.revision,
                    audit.records.clone(),
                    audit.tip.clone(),
                    audit.no_execution,
                    audit.replacement_revision,
                ) == expected,
                "c1_lineage_substitution",
            )?;
            let completion = completion.ok_or(crate::Error("c1_completion_unqualified"))?;
            self.accept(&phase, &completion)?;
            Ok((audit, completion))
        })();
        // Close endpoints before joining error/unwind paths. No timeout or DATA
        // reply permits reuse; failure revokes and remains fenced for teardown.
        drop(signals);
        drop(rx);
        if operation.is_err() {
            phase.revoke();
            self.authority.revoke();
            self.mode.set(ActorMode::Fenced);
        }
        let joined = reader.join().and_then(|_| unit.check());
        if joined.is_err() {
            self.authority.revoke();
            self.mode.set(ActorMode::Fenced);
        }
        drop(reader);
        if operation.is_ok() && joined.is_ok() {
            // Normal phase retirement must not revoke the original scope owner.
            phase.retire();
        }
        drop(frozen);
        drop(stores);
        match (operation, joined) {
            (Ok((audit, completion)), Ok(())) => {
                if let Some(reuse) = &self.reuse {
                    if reuse.stage.get() == ReuseStage::A {
                        self.retired = Some(RetiredRead {
                            completion,
                            view: retired_view.unwrap(),
                        });
                        reuse.stage.set(ReuseStage::Write);
                    } else {
                        reuse.stage.set(ReuseStage::Done);
                    }
                }
                fence.completed = true;
                reuse_fence.completed = true;
                self.mode.set(ActorMode::Ready);
                Ok(audit)
            }
            (_, Err(error)) => Err(error),
            (Err(error), Ok(())) => Err(error),
        }
    }
    fn accept(&self, phase: &Arc<Phase>, completion: &Completion) -> crate::Result<()> {
        require(
            Arc::ptr_eq(phase, &completion.phase) && Arc::ptr_eq(&phase.key, &completion.key),
            "c1_completion_phase",
        )?;
        phase.check()?;
        require(
            phase.reader_retired.load(Ordering::Acquire),
            "c1_reader_not_retired",
        )?;
        require(
            phase
                .consumed
                .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                .is_ok(),
            "c1_completion_reused",
        )
    }
}
