//! Closed, test-only pending-Verify/ContributorA routes. Journal stays parent-local Rc. DATA
//! outcomes report publication separately from native lease qualification.
use super::{
    budget::{ControlUnit, SharedStop},
    effect, host,
    journal::{Journal, TrustedControllerCaller},
    publication::OwnershipLogIo,
    types::*,
    *,
};
use crate::{
    coordination::native::captured_sources::{
        ContributorASourceBundle, OriginalSourceOwners, SourceFault,
    },
    coordination::native::local_checkpoint as k,
    storage::{EvidenceIo, SystemEvidenceIo, WorkspaceGuard},
};
use serde_json::{Value, json};
use std::{
    cell::{Cell, RefCell},
    fs::{self, File, OpenOptions},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    rc::Rc,
    sync::{Arc, atomic::AtomicBool},
    time::{Duration, Instant},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Boundary {
    BeforeStage,
    BeforeConfirm,
    AfterOrdinary,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Action {
    NativeBytes,
    NativeInode,
    NativeNamespace,
    WitnessBytes,
    LedgerBytes,
    LedgerInode,
    LedgerNamespace,
    LedgerManifestBytes,
    LedgerBaselineInode,
    LedgerFrameBytes,
    LedgerFrameInode,
    Stop,
    Expire,
    RetirePhase,
    DomainLoss,
    WriteAlias,
    Panic,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum IoFault {
    Begin,
    Advance,
    Finish,
    StageFile,
    StageDir,
    ConfirmFile,
    ConfirmDir,
    FinishVerified,
}
#[derive(Clone, Copy, Debug)]
pub(crate) enum Fault {
    Source(Boundary, SourceFault),
    Drift(Boundary, Action),
    Io(IoFault),
    DropCompletion,
    LateCompletion,
    Binding(BindingFault),
    ExistingKey,
    None,
}
#[derive(Clone, Copy, Debug)]
pub(crate) enum BindingFault {
    Key,
    Revision,
    Plan,
    Handle,
    Prior,
}
#[derive(Clone, Copy, Debug)]
pub(super) enum Event {
    OwnershipIntentVerified,
    PublicationAttempted,
    StageAcknowledged,
    ConfirmObserved,
    FinishVerified,
    OrdinaryCommitted,
    Qualified,
}
#[derive(Default)]
pub(super) struct Progress {
    attempted: Cell<bool>,
    stage: Cell<bool>,
    confirm: Cell<bool>,
    finish: Cell<bool>,
    ordinary: RefCell<Option<MutationResult>>,
    qualified: Cell<bool>,
    pub hit: Cell<bool>,
    ownership_syncs: Cell<usize>,
    frame_file_syncs: Cell<usize>,
    frame_dir_syncs: Cell<usize>,
    fault: Option<IoFault>,
}
impl Progress {
    pub(super) fn note(&self, event: Event) -> Result<()> {
        match event {
            Event::OwnershipIntentVerified => (),
            Event::PublicationAttempted => self.attempted.set(true),
            Event::StageAcknowledged => self.stage.set(true),
            Event::ConfirmObserved => self.confirm.set(true),
            Event::FinishVerified => {
                self.finish.set(true);
                if self.fault == Some(IoFault::FinishVerified) {
                    self.hit.set(true);
                    return Err(crate::Error("local_checkpoint_finish_tail_fault"));
                }
            }
            Event::OrdinaryCommitted => (),
            Event::Qualified => self.qualified.set(true),
        }
        Ok(())
    }
    fn json(&self) -> Value {
        json!({"publication_attempted":self.attempted.get(), "stage_acknowledged":self.stage.get(),
            "confirm_observed":self.confirm.get(), "finish_verified":self.finish.get(),
            "ordinary_committed":self.ordinary.borrow().is_some(), "qualified_close":self.qualified.get(),
            "fault_reached":self.hit.get(),"ownership_syncs":self.ownership_syncs.get(),
            "frame_file_syncs":self.frame_file_syncs.get(),"frame_dir_syncs":self.frame_dir_syncs.get()})
    }
}
// No public constructor or wire representation: only the full Journal window
// can mint this after the actual ordinary Committed and final qualified close.
pub(crate) struct QualifiedClose {
    target: Target,
    key: Arc<k::WindowKey>,
}
impl QualifiedClose {
    pub(crate) fn matches(&self, target: &Target, key: &Arc<k::WindowKey>) -> bool {
        self.target.same(target) && Arc::ptr_eq(&self.key, key)
    }
}
pub(super) struct Resource {
    pub(super) path: PathBuf,
    fd: File,
    pub(super) id: (u64, u64),
    mode: u32,
    uid: u32,
    bytes: Option<Vec<u8>>,
    pub(super) roster: Option<Vec<std::ffi::OsString>>,
}
fn directory_names(path: &Path) -> Result<Vec<std::ffi::OsString>> {
    let mut names = Vec::new();
    for entry in fs::read_dir(path)? {
        require(names.len() < 258, "local_checkpoint_t_roster_bound")?;
        names.push(entry?.file_name());
    }
    names.sort();
    Ok(names)
}
impl Resource {
    pub(super) fn capture(path: PathBuf, directory: bool, immutable: bool) -> Result<Self> {
        let fd = OpenOptions::new()
            .read(true)
            .custom_flags(
                libc::O_NOFOLLOW
                    | libc::O_CLOEXEC
                    | libc::O_NONBLOCK
                    | if directory { libc::O_DIRECTORY } else { 0 },
            )
            .open(&path)?;
        let m = fd.metadata()?;
        require(
            if directory {
                m.is_dir()
            } else {
                m.is_file() && m.nlink() == 1
            },
            "local_checkpoint_t_resource",
        )?;
        let bytes = if immutable {
            Some(crate::read_fs::read_regular(&path, MIB)?)
        } else {
            None
        };
        let r = Self {
            roster: if directory {
                Some(directory_names(&path)?)
            } else {
                None
            },
            path,
            fd,
            id: (m.dev(), m.ino()),
            mode: m.mode(),
            uid: m.uid(),
            bytes,
        };
        r.check()?;
        Ok(r)
    }
    pub(super) fn check(&self) -> Result<()> {
        let m = fs::symlink_metadata(&self.path)?;
        let fd = self.fd.metadata()?;
        require(
            !m.file_type().is_symlink()
                && (m.dev(), m.ino()) == self.id
                && (fd.dev(), fd.ino()) == self.id
                && m.mode() == self.mode
                && m.uid() == self.uid
                && (m.is_dir() || m.nlink() == 1),
            "local_checkpoint_t_resource",
        )?;
        if let Some(bytes) = &self.bytes {
            require(
                crate::read_fs::read_regular(&self.path, MIB)? == *bytes,
                "local_checkpoint_t_resource_bytes",
            )?;
        }
        Ok(())
    }
}
struct Binding {
    profile: k::Profile,
    root: PathBuf,
    k_owner: PathBuf,
    plan: Plan,
    prior: Checkpoint,
    key: String,
    unit: Arc<ControlUnit>,
    stop: Arc<AtomicBool>,
    resources: Vec<Resource>,
    initial_inventory: Value,
    start_record: Record,
}
#[derive(Clone)]
pub(crate) struct Target(Arc<Binding>);
impl Target {
    pub(crate) fn profile(&self) -> &k::Profile {
        &self.0.profile
    }
    fn charges(&self) -> Result<(usize, usize, usize, usize)> {
        let original = &self.0.initial_inventory;
        Ok((
            original["future_bytes"]
                .as_u64()
                .ok_or(crate::Error("local_checkpoint_charges"))? as usize,
            original["future_frames"]
                .as_u64()
                .ok_or(crate::Error("local_checkpoint_charges"))? as usize,
            original["stop_bytes"]
                .as_u64()
                .ok_or(crate::Error("local_checkpoint_charges"))? as usize,
            original["stop_frames"]
                .as_u64()
                .ok_or(crate::Error("local_checkpoint_charges"))? as usize,
        ))
    }
    pub(crate) fn same(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
    pub(crate) fn unit(&self) -> &Arc<ControlUnit> {
        &self.0.unit
    }
    pub(crate) fn stop(&self) -> Arc<AtomicBool> {
        self.0.stop.clone()
    }
    pub(crate) fn k_owner(&self) -> &Path {
        &self.0.k_owner
    }
    pub(crate) fn root(&self) -> &Path {
        &self.0.root
    }
    pub(crate) fn workspace(&self) -> &crate::native_delivery::wire::Workspace {
        &self.0.plan.workspace_binding
    }
    pub(crate) fn query(&self) -> crate::coordination::native::types::ProgressQuery {
        let p = &self.0.plan;
        crate::coordination::native::types::ProgressQuery {
            contract: crate::coordination::native::CONTRACT.into(),
            authority_id: p.coordination_authority_id.clone(),
            batch_ref: p.batch_ref.clone(),
            now_unix_ms: 10,
            max_age_ms: self
                .0
                .profile
                .source()
                .map_or(p.limits.batch_ms, |s| s.query_age()),
        }
    }
    pub(crate) fn validate_resources(&self, forbidden: &[(u64, u64)]) -> Result<()> {
        for (i, r) in self.0.resources.iter().enumerate() {
            r.check()?;
            if let Some(original) = &r.roster {
                let mut current = directory_names(&r.path)?;
                if r.path == self.0.root.join(DIRECTORY) {
                    current.retain(|n| n != "000003.json" && n != "000004.json");
                }
                require(current == *original, "local_checkpoint_t_write_set")?;
            }
            require(
                !forbidden.contains(&r.id) && !self.0.resources[..i].iter().any(|p| p.id == r.id),
                "local_checkpoint_write_alias",
            )?;
        }
        Ok(())
    }
    pub(crate) fn inject_write_alias(&self) -> Result<()> {
        self.alias_to(&self.root().join(crate::ledger::MARKER))
    }
    fn alias_to(&self, source: &Path) -> Result<()> {
        let path = self
            .0
            .resources
            .iter()
            .find(|r| r.path.file_name().is_some_and(|n| n == "ownership.log"))
            .ok_or(crate::Error("local_checkpoint_t_log"))?
            .path
            .clone();
        fs::rename(&path, path.with_extension("saved"))?;
        fs::hard_link(source, path)?;
        Ok(())
    }
}
pub(crate) struct ParentTarget {
    journal: Rc<Journal>,
    target: Target,
    source_owners: Option<OriginalSourceOwners>,
}
struct Timing(Instant, &'static str);
impl Drop for Timing {
    fn drop(&mut self) {
        use std::io::Write;
        let _ = writeln!(
            std::io::stderr().lock(),
            "T_LOCAL_CHECKPOINT kind={} elapsed_ms={} unwinding={}",
            self.1,
            self.0.elapsed().as_millis(),
            std::thread::panicking()
        );
    }
}
pub(crate) fn timeout(value: Option<&str>) -> Result<Duration> {
    let ms = value.map_or(Ok(30_000), |v| {
        v.parse::<u64>()
            .map_err(|_| crate::Error("local_checkpoint_timeout"))
    })?;
    require((1..=120_000).contains(&ms), "local_checkpoint_timeout")?;
    Ok(Duration::from_millis(ms))
}
impl ParentTarget {
    pub(crate) fn target(&self) -> &Target {
        &self.target
    }
    pub(crate) fn create(
        root: &Path,
        inventory: &Path,
        k_owner: &Path,
        plan: Plan,
    ) -> Result<Self> {
        Self::create_profile(
            root,
            inventory,
            k_owner,
            plan,
            k::Profile::PendingVerify,
            None,
        )
    }
    pub(crate) fn create_source(
        root: &Path,
        inventory: &Path,
        k_owner: &Path,
        plan: Plan,
        bundle: Arc<ContributorASourceBundle>,
        owners: OriginalSourceOwners,
    ) -> Result<Self> {
        require(owners.owns(&bundle), "source_checkpoint_original_owners")?;
        bundle.pure()?;
        Self::create_profile(
            root,
            inventory,
            k_owner,
            plan,
            k::Profile::ContributorA(bundle),
            Some(owners),
        )
    }
    fn create_profile(
        root: &Path,
        inventory: &Path,
        k_owner: &Path,
        plan: Plan,
        profile: k::Profile,
        source_owners: Option<OriginalSourceOwners>,
    ) -> Result<Self> {
        let _timing = Timing(Instant::now(), "setup-run-start");
        let config = match std::env::var("COVEN_CONTROLLED_METADATA_TIMEOUT_MS") {
            Ok(v) => Some(v),
            Err(std::env::VarError::NotPresent) => None,
            Err(_) => return Err(crate::Error("local_checkpoint_timeout")),
        };
        let allowance = timeout(config.as_deref())?;
        let stop = SharedStop::new();
        let flag = stop.flag();
        let unit = Arc::new(ControlUnit::new(Instant::now() + allowance, stop)?);
        unit.check()?;
        let caller =
            TrustedControllerCaller::controlled(root, inventory, vec![plan.clone()], true)?;
        unit.check()?;
        let journal = Rc::new(Journal::new(caller));
        let request = Request {
            contract: CONTRACT.into(),
            authority_id: plan.authority_id.clone(),
            request_id: "checkpoint-run".into(),
            expected_revision: 0,
            at_unix_ms: 10,
            operation: Operation::Run,
            payload: RequestPayload::Run(PlanSelector {
                plan_ref: reference(Domain::Plan, &plan)?,
            }),
        };
        let (record, mut secret) = host::starting(&plan, request)?;
        // DATA-only size witness required by ordinary Journal::start. It is
        // never submitted, persisted, or converted into Owner/LiveOwner authority.
        let owner = host::owner_record(
            &record,
            &reference(Domain::Owner, &"inert-owner-bound")?,
            "0".repeat(64),
            10,
        )?;
        let start_record = record.clone();
        let start = journal.start(record, secret, &owner, &unit, &SystemEvidenceIo);
        drop(owner);
        secret.fill(0);
        let (started, permit) = start?;
        require(
            started.durability == Durability::Committed && permit.is_some(),
            "local_checkpoint_start",
        )?;
        drop(permit); // Retire metadata StartPermit; NEVER construct/invoke Owner.
        let guard = unit.guard(root)?;
        let h = journal.load_with_unit(&guard, &unit)?;
        require(h.frames == 2, "local_checkpoint_start_revision")?;
        let prior = h.latest.ok_or(crate::Error("local_checkpoint_prior"))?;
        drop(guard);
        let mut resources = vec![
            Resource::capture(root.join(DIRECTORY), true, false)?,
            Resource::capture(inventory.into(), true, false)?,
            Resource::capture(inventory.join("catalog"), false, true)?,
            Resource::capture(inventory.join("ownership.log"), false, false)?,
            Resource::capture(root.join(DIRECTORY).join(".batch.lock"), false, true)?,
        ];
        for rev in 1..=2 {
            resources.push(Resource::capture(
                root.join(DIRECTORY).join(format!("{rev:06}.json")),
                false,
                true,
            )?);
        }
        let initial_inventory = journal.test_inventory()?;
        let target = Target(Arc::new(Binding {
            key: if profile.source().is_some() {
                "local-contributor-a".into()
            } else {
                "local-pending-verify".into()
            },
            profile,
            root: root.into(),
            k_owner: k_owner.into(),
            plan,
            prior,
            unit,
            stop: flag,
            resources,
            initial_inventory,
            start_record,
        }));
        target.validate_resources(&[])?;
        Ok(Self {
            journal,
            target,
            source_owners,
        })
    }
    pub(crate) fn apply_source_fault(&self, fault: SourceFault) -> Result<()> {
        apply_source(&self.target, self.source_owners.as_ref(), fault)
    }
    pub(crate) fn inspect(&self) -> Result<Value> {
        let guard = self.target.unit().guard(self.journal.root())?;
        let h = self.journal.load_with_unit(&guard, self.target.unit())?;
        Ok(
            json!({"frames":h.frames,"checkpoint":h.latest,"inventory":self.journal.test_inventory()?,"ownership_envelopes":self.journal.local_log_events()?,
            "initial_inventory":self.target.0.initial_inventory}),
        )
    }
    pub(crate) fn run(&self, lease: k::Lease, fault: Fault) -> Result<Audit> {
        let _timing = Timing(Instant::now(), "qualified-target");
        let progress = Rc::new(Progress {
            fault: match fault {
                Fault::Io(f) => Some(f),
                _ => None,
            },
            ..Progress::default()
        });
        let mut error = None;
        let attempt = std::panic::catch_unwind(std::panic::AssertUnwindSafe(
            || -> Result<Option<QualifiedClose>> {
                let capsule = lease.capsule();
                let mapped = require(
                    self.target.same(capsule.target()),
                    "local_checkpoint_target",
                )
                .and_then(|()| {
                    effect::map_native_facts(
                        &self.journal,
                        &self.target.0.prior,
                        capsule.proof(),
                        10,
                        self.target.unit(),
                    )
                });
                Ok(
                    match mapped.and_then(|next| {
                        effect::checkpoint_record(
                            &self.target.0.prior,
                            next,
                            self.target.0.key.clone(),
                            10,
                            None,
                            None,
                        )
                    }) {
                        Ok(mut record) => {
                            if let Fault::Binding(change) = fault {
                                match change {
                                    BindingFault::Key => {
                                        record.request.request_id.push_str("-foreign")
                                    }
                                    BindingFault::Revision => {
                                        record.request.expected_revision = 4;
                                        record.checkpoint.revision = 5;
                                    }
                                    BindingFault::Plan => {
                                        record.checkpoint.plan_ref =
                                            reference(Domain::Plan, &"foreign")?
                                    }
                                    BindingFault::Handle => {
                                        record.checkpoint.handle_ref =
                                            Some(reference(Domain::Handle, &"foreign")?)
                                    }
                                    BindingFault::Prior => {
                                        if let JournalPayload::Checkpoint(p) =
                                            &mut record.request.payload
                                        {
                                            p.previous_checkpoint_ref =
                                                reference(Domain::Checkpoint, &"foreign")?;
                                        }
                                    }
                                }
                                if let JournalPayload::Checkpoint(p) = &mut record.request.payload {
                                    p.checkpoint = record.checkpoint.clone();
                                }
                            }
                            if matches!(fault, Fault::ExistingKey) {
                                record = self.target.0.start_record.clone();
                                progress.hit.set(true);
                            }
                            let window = Window {
                                source_owners: self.source_owners.as_ref(),
                                journal: &self.journal,
                                target: &self.target,
                                capsule,
                                record: &record,
                                progress: progress.clone(),
                                fault,
                                close: RefCell::new(None),
                            };
                            let io = FaultIo {
                                progress: &progress,
                                fault,
                                ownership: Cell::new(0),
                                files: Cell::new(0),
                                dirs: Cell::new(0),
                            };
                            if let Err(e) = self.journal.qualified_local(
                                &record,
                                self.target.unit(),
                                &io,
                                &window,
                            ) {
                                error = Some(e.code().to_owned());
                            }
                            window.close.borrow_mut().take()
                        }
                        Err(e) => {
                            error = Some(e.code().to_owned());
                            None
                        }
                    },
                )
            },
        )); // Journal guard, Window and all projection borrows retire on unwind too.
        let close = match attempt {
            Ok(Ok(close)) => close,
            Ok(Err(e)) => {
                error = Some(e.code().to_owned());
                None
            }
            Err(_) => {
                error = Some("local_checkpoint_parent_panicked".into());
                None
            }
        };
        let actual = progress.ordinary.borrow().clone();
        let source = lease.capsule().source_summary();
        let close = if matches!(fault, Fault::DropCompletion) {
            progress.hit.set(true);
            None
        } else {
            close
        };
        if matches!(fault, Fault::LateCompletion) && actual.is_some() && close.is_some() {
            progress.hit.set(true);
            while Instant::now() < self.target.unit().deadline() {
                std::thread::sleep(
                    self.target
                        .unit()
                        .deadline()
                        .saturating_duration_since(Instant::now()),
                );
            }
        }
        let retirement = lease.finish(close);
        let timely_join = self.target.unit().check();
        if let Err(e) = &timely_join {
            error.get_or_insert_with(|| e.code().to_owned());
        }
        let qualified = retirement.as_ref().is_ok_and(|r| r.qualified)
            && progress.qualified.get()
            && timely_join.is_ok();
        let outcome = if let Some(result) = actual {
            if qualified {
                ClosedOutcome::CommittedAndQualified(result)
            } else {
                ClosedOutcome::CommittedButUnqualified(result)
            }
        } else if progress.attempted.get() {
            ClosedOutcome::PublicationUncertain
        } else {
            ClosedOutcome::RefusedBeforePublication
        };
        if let Err(e) = &retirement {
            error.get_or_insert_with(|| e.code().to_owned());
        }
        let roster = retirement
            .ok()
            .map(|r| json!({"k_files":r.k_files,"ledger_files":r.ledger_files,"k_bytes":r.k_bytes,"ledger_bytes":r.ledger_bytes,
                "protected_aliases":r.protected_aliases,"t_file_pins":self.target.0.resources.iter().filter(|r|r.roster.is_none()).count(),
                "t_directory_pins":self.target.0.resources.iter().filter(|r|r.roster.is_some()).count()}));
        Ok(Audit {
            source,
            outcome,
            progress: progress.json(),
            error,
            roster,
        })
    }
    pub(crate) fn direct_replay_start(&self) -> Result<Value> {
        let guard = self.target.unit().guard(self.journal.root())?;
        let h = self.journal.load_with_unit(&guard, self.target.unit())?;
        let stage = h
            .entries
            .get("checkpoint-run")
            .ok_or(crate::Error("local_checkpoint_start"))?
            .stage
            .clone();
        let record = stage.record.ok_or(crate::Error("local_checkpoint_start"))?;
        drop(guard);
        let result = self
            .journal
            .apply(record, self.target.unit(), &SystemEvidenceIo)?;
        Ok(serde_json::to_value(result)?)
    }
    /// Explicit Direct regression probe, never called by the qualified route.
    pub(crate) fn direct_recover_checkpoint(&self) -> Result<Value> {
        let guard = self.target.unit().guard(self.journal.root())?;
        let h = self.journal.load_with_unit(&guard, self.target.unit())?;
        let record = h
            .entries
            .get(&self.target.0.key)
            .and_then(|e| e.stage.record.clone())
            .ok_or(crate::Error("local_checkpoint_no_pending_record"))?;
        drop(guard);
        Ok(serde_json::to_value(self.journal.apply(
            record,
            self.target.unit(),
            &SystemEvidenceIo,
        )?)?)
    }
}
enum ClosedOutcome {
    RefusedBeforePublication,
    PublicationUncertain,
    CommittedButUnqualified(MutationResult),
    CommittedAndQualified(MutationResult),
}
pub(crate) struct Audit {
    source: Option<Value>,
    outcome: ClosedOutcome,
    progress: Value,
    error: Option<String>,
    roster: Option<Value>,
}
impl Audit {
    pub(crate) fn json(&self) -> Value {
        let (kind, result) = match &self.outcome {
            ClosedOutcome::RefusedBeforePublication => ("RefusedBeforePublication", None),
            ClosedOutcome::PublicationUncertain => ("PublicationUncertain", None),
            ClosedOutcome::CommittedButUnqualified(r) => ("CommittedButUnqualified", Some(r)),
            ClosedOutcome::CommittedAndQualified(r) => ("CommittedAndQualified", Some(r)),
        };
        json!({"outcome":kind,"actual_mutation_result":result,"progress":self.progress,"error":self.error,"roster":self.roster,"source":self.source})
    }
}
pub(super) struct Window<'a> {
    source_owners: Option<&'a OriginalSourceOwners>,
    journal: &'a Journal,
    target: &'a Target,
    capsule: &'a k::Capsule,
    record: &'a Record,
    pub progress: Rc<Progress>,
    fault: Fault,
    close: RefCell<Option<QualifiedClose>>,
}
impl Window<'_> {
    pub(super) fn entry(
        &self,
        prior: Option<&Checkpoint>,
        record: &Record,
        unit: &ControlUnit,
        charges: (usize, usize, usize, usize),
    ) -> Result<()> {
        if matches!(self.fault, Fault::Binding(_)) {
            self.progress.hit.set(true);
        }
        require(
            charges == self.target.charges()?,
            "local_checkpoint_charges",
        )?;
        require(
            self.target.same(self.capsule.target())
                && std::ptr::eq(unit, self.target.unit().as_ref())
                && prior == Some(&self.target.0.prior)
                && record == self.record
                && record.request.expected_revision == 2
                && record.request.request_id == self.target.0.key,
            "local_checkpoint_target",
        )?;
        let cp = &record.checkpoint;
        let source_selection = self
            .target
            .profile()
            .source()
            .map(|s| s.selection())
            .transpose()?;
        require(
            matches!(&record.request.payload, JournalPayload::Checkpoint(p)
            if p.previous_checkpoint_ref == reference(Domain::Checkpoint,&self.target.0.prior)?),
            "local_checkpoint_prior",
        )?;
        require(
            cp.revision == 3
                && cp.phase == Phase::Starting
                && cp.owner_ref.is_none()
                && !cp.stop_requested
                && record.claim.is_none()
                && record.owner.is_none()
                && record.handle.is_none()
                && record.cleanup_scope.is_none()
                && cp.roles.len() == 4
                && cp.composition_vector_ref.is_none()
                && cp.report_intent_refs == self.target.0.prior.report_intent_refs
                && cp.blockers == self.target.0.prior.blockers
                && cp.next_gate == self.target.0.prior.next_gate
                && cp
                    .roles
                    .iter()
                    .zip(&self.target.0.plan.roles)
                    .enumerate()
                    .all(|(i, (r, p))| {
                        r.caller == p.caller
                            && r.assignment_revision
                                == (if self.target.profile().source().is_some() {
                                    u64::from(i == 0)
                                } else {
                                    u64::from(p.purpose == Purpose::Verify)
                                })
                            && r.selection.as_ref()
                                == (if i == 0 {
                                    source_selection.as_ref()
                                } else {
                                    None
                                })
                            && r.operations.reserve.is_none()
                            && r.operations.admit.is_none()
                            && r.operations.cancel.is_none()
                            && r.evidence_refs.is_empty()
                            && r.reservation_ref.is_none()
                            && r.admission_ref.is_none()
                            && r.seal_ref.is_none()
                            && r.result_artifact_ref.is_none()
                            && r.consumption_ref.is_none()
                            && r.verification_ref.is_none()
                            && r.human_decision_ref.is_none()
                    }),
            "local_checkpoint_fixed_profile",
        )?;
        super::journal::preserve(&self.target.0.prior, cp)
    }
    pub(super) fn check(
        &self,
        at: Boundary,
        guard: &WorkspaceGuard,
        unit: &ControlUnit,
    ) -> Result<()> {
        if let Fault::Source(boundary, action) = self.fault {
            if boundary == at {
                apply_source(self.target, self.source_owners, action)?;
                self.progress.hit.set(true);
            }
        }
        if let Fault::Drift(boundary, action) = self.fault {
            if boundary == at {
                if action == Action::Panic {
                    self.progress.hit.set(true);
                }
                self.capsule.inject(action)?;
                self.progress.hit.set(true);
            }
        }
        self.capsule.validate(self.target, guard, unit)
    }
    pub(super) fn after_ordinary(
        &self,
        ordinary: &Result<MutationResult>,
        guard: &WorkspaceGuard,
        unit: &ControlUnit,
    ) -> Result<()> {
        if let Ok(result) = ordinary {
            if result.durability == Durability::Committed {
                *self.progress.ordinary.borrow_mut() = Some(result.clone());
                self.progress.note(Event::OrdinaryCommitted)?;
                self.journal.local_committed_close(
                    self.record,
                    guard,
                    unit,
                    self.target.charges()?,
                )?;
            }
        }
        self.check(Boundary::AfterOrdinary, guard, unit)?;
        if self.progress.ordinary.borrow().is_some() {
            *self.close.borrow_mut() = Some(QualifiedClose {
                target: self.target.clone(),
                key: self.capsule.key(),
            });
            self.progress.note(Event::Qualified)?;
        }
        Ok(())
    }
}
fn apply_source(
    target: &Target,
    owners: Option<&OriginalSourceOwners>,
    fault: SourceFault,
) -> Result<()> {
    let source = target
        .profile()
        .source()
        .ok_or(crate::Error("source_checkpoint_profile"))?;
    let owners = owners.ok_or(crate::Error("source_checkpoint_owners"))?;
    match fault {
        SourceFault::DropGeneration => owners.retire_generation(),
        SourceFault::DropClock => owners.retire_clock(),
        SourceFault::Clock(now) => owners.set_clock(now),
        SourceFault::Alias => target.alias_to(&source.source_path())?,
        _ => source.apply(fault)?,
    }
    Ok(())
}
struct FaultIo<'a> {
    progress: &'a Progress,
    fault: Fault,
    ownership: Cell<usize>,
    files: Cell<usize>,
    dirs: Cell<usize>,
}
impl FaultIo<'_> {
    fn fail(&self, actual: IoFault) -> std::io::Result<()> {
        if matches!(self.fault, Fault::Io(selected) if selected == actual) {
            self.progress.hit.set(true);
            return Err(std::io::Error::other("local_checkpoint_ack_fault"));
        }
        Ok(())
    }
}
impl EvidenceIo for FaultIo<'_> {
    fn write(&self, f: &mut File, bytes: &[u8]) -> std::io::Result<()> {
        SystemEvidenceIo.write(f, bytes)
    }
    fn sync_file(&self, f: &File) -> std::io::Result<()> {
        SystemEvidenceIo.sync_file(f)?;
        let count = self.files.get() + 1;
        self.files.set(count);
        self.progress.frame_file_syncs.set(count);
        self.fail(if count == 1 {
            IoFault::StageFile
        } else {
            IoFault::ConfirmFile
        })
    }
    fn sync_dir(&self, p: &Path) -> std::io::Result<()> {
        SystemEvidenceIo.sync_dir(p)?;
        let count = self.dirs.get() + 1;
        self.dirs.set(count);
        self.progress.frame_dir_syncs.set(count);
        self.fail(if count == 1 {
            IoFault::StageDir
        } else {
            IoFault::ConfirmDir
        })
    }
}
impl OwnershipLogIo for FaultIo<'_> {
    fn sync_ownership_log(&self, f: &File) -> std::io::Result<()> {
        SystemEvidenceIo.sync_ownership_log(f)?;
        let count = self.ownership.get() + 1;
        self.ownership.set(count);
        self.progress.ownership_syncs.set(count);
        self.fail(match count {
            1 => IoFault::Begin,
            2 => IoFault::Advance,
            _ => IoFault::Finish,
        })
    }
}
