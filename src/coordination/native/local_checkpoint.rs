//! Private fixed pending-Verify checkpoint. Owned capabilities only; never an
//! operational effect permit, Source callback adapter, or second allocator.
use super::{
    authority_domain::{AssociationPin, TrustedBootstrapSelection},
    captured_sources::{ContributorASourceBundle, SourceFault},
    controller::*,
    historical_read_context::{ControlledUnitTiming, PinnedFile, ReplaceSelection},
    store,
    trust::*,
    types::*,
    *,
};
use crate::{
    native_delivery::wire::Workspace,
    native_profile::FileIdentity,
    native_sources::artifacts::{
        ArtifactBudget, ArtifactStore, BudgetInventory, BudgetReadOrigin, QualifiedBudgetReadView,
    },
    storage::WorkspaceGuard,
    team_controller::local_checkpoint as t,
};
use std::{
    cell::{Cell, RefCell},
    fs::{self, File, OpenOptions},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc,
    },
    thread::{self, JoinHandle},
    time::Duration,
};

// Fixed pending-Verify owner JSON: retain the existing decode ceiling, enforced
// against the opened regular FD BEFORE allocating any input-sized buffer.
pub(crate) const OWNER_RECORD_LIMIT: usize = 256 * 1024;
#[derive(Clone)]
pub(crate) enum Profile {
    PendingVerify,
    ContributorA(Arc<ContributorASourceBundle>),
}
impl Profile {
    pub(crate) fn same(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::PendingVerify, Self::PendingVerify) => true,
            (Self::ContributorA(a), Self::ContributorA(b)) => Arc::ptr_eq(a, b),
            _ => false,
        }
    }
    pub(crate) fn source(&self) -> Option<&Arc<ContributorASourceBundle>> {
        if let Self::ContributorA(b) = self {
            Some(b)
        } else {
            None
        }
    }
}

/// Implemented by the concrete owned seed, never by a live Rc fixture. The only
/// call consumes the seed INSIDE the actor, before any actual allocator exists.
pub(crate) trait ActorFactory: Send + 'static {
    fn authorize_target(&self, target: &t::Target) -> crate::Result<()>;
    fn construct(self, units: &Arc<Units>) -> crate::Result<ActorState>;
}
pub(crate) struct ActorState {
    pub(super) engine: NativeCoordination,
    pub(super) budget: ArtifactBudget,
    pub(super) stores: Vec<Rc<RefCell<ArtifactStore>>>,
    pub(super) owner_directory: PathBuf,
    pub(super) selection: TrustedBootstrapSelection,
    // Deny-only inode roster taken from the original owned profile/selector FDs.
    pub(super) protected_ids: Vec<(u64, u64)>,
}
pub(crate) struct Units {
    pub t: Arc<crate::team_controller::ControlUnit>,
    pub k: Arc<EffectBudget>,
}
impl Units {
    fn original(target: &t::Target) -> crate::Result<Arc<Self>> {
        let t = target.unit().clone();
        let k = Arc::new(EffectBudget::controlled(t.deadline(), target.stop())?);
        let units = Arc::new(Self { t, k });
        units.check(target)?;
        Ok(units)
    }
    fn check(&self, target: &t::Target) -> crate::Result<()> {
        require(
            Arc::ptr_eq(&self.t, target.unit())
                && self.k.same_unit(self.t.deadline(), &target.stop()),
            "local_checkpoint_unit",
        )?;
        self.k.check()?;
        self.t.check()
    }
}
pub(crate) struct WindowKey {
    _private: (),
}
struct Phase {
    key: Arc<WindowKey>,
    live: AtomicBool,
    retired: AtomicBool,
    consumed: AtomicBool,
    units: Arc<Units>,
    origin: BudgetReadOrigin,
    target: t::Target,
    domain: Arc<AssociationPin>,
    query_hash: String,
}
#[derive(PartialEq, Eq)]
enum Purpose {
    ProjectionCheckpoint,
    ContributorACheckpoint,
    HistoricalLineage,
}
#[derive(Clone, Copy)]
pub(crate) enum Tamper {
    Query,
    Unit,
    Purpose,
    Origin,
    SourceWindow,
    SourceHorizon,
    SourceClock,
}
impl Phase {
    fn check(&self) -> crate::Result<()> {
        require(self.live.load(Ordering::Acquire), "local_checkpoint_phase")
    }
    fn revoke(&self) {
        self.live.store(false, Ordering::Release);
    }
}
pub(super) struct DirectoryPin {
    path: PathBuf,
    fd: File,
    id: (u64, u64, u32, u32),
    names: Option<Vec<String>>,
}
fn names(path: &Path) -> crate::Result<Vec<String>> {
    let mut names = Vec::new();
    for e in fs::read_dir(path)? {
        require(names.len() < 256, "local_checkpoint_roster_bound")?;
        names.push(
            e?.file_name()
                .into_string()
                .map_err(|_| crate::Error("local_checkpoint_name"))?,
        );
    }
    names.sort();
    Ok(names)
}
impl DirectoryPin {
    pub(super) fn capture(path: PathBuf, roster: bool) -> crate::Result<Self> {
        let fd = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(&path)?;
        let m = fd.metadata()?;
        let pin = Self {
            names: if roster { Some(names(&path)?) } else { None },
            path,
            fd,
            id: (m.dev(), m.ino(), m.mode(), m.uid()),
        };
        pin.check()?;
        Ok(pin)
    }
    pub(super) fn check(&self) -> crate::Result<()> {
        let m = fs::symlink_metadata(&self.path)?;
        let held = self.fd.metadata()?;
        require(
            m.is_dir()
                && !m.file_type().is_symlink()
                && (m.dev(), m.ino(), m.mode(), m.uid()) == self.id
                && (held.dev(), held.ino(), held.mode(), held.uid()) == self.id,
            "local_checkpoint_directory",
        )?;
        if let Some(original) = &self.names {
            require(
                names(&self.path)? == *original,
                "local_checkpoint_namespace",
            )?;
        }
        Ok(())
    }
}
pub(super) struct WorkspaceBindingCapture {
    root: PathBuf,
    workspace: Workspace,
    files: Vec<PinnedFile>,
    directories: Vec<DirectoryPin>,
}
impl WorkspaceBindingCapture {
    pub(super) fn capture(root: &Path, workspace: &Workspace) -> crate::Result<Self> {
        let epoch = root
            .join(crate::ledger::DIRECTORY)
            .join(&workspace.epoch_id);
        let frames = epoch.join("frames");
        // Pin before canonical reading, then validate the same set afterwards.
        let directories = vec![
            DirectoryPin::capture(root.join(crate::ledger::DIRECTORY), false)?,
            DirectoryPin::capture(epoch.clone(), true)?,
            DirectoryPin::capture(frames.clone(), true)?,
        ];
        let mut paths = vec![
            root.join(crate::ledger::MARKER),
            epoch.join("manifest.json"),
        ];
        if epoch.join("baseline.tasks.bytes").exists() {
            paths.push(epoch.join("baseline.tasks.bytes"));
        }
        for name in names(&frames)? {
            paths.push(frames.join(name));
        }
        require(paths.len() <= 258, "local_checkpoint_ledger_bound")?;
        let mut files = Vec::new();
        let mut total = 0u64;
        for path in paths {
            let estimated = total
                .checked_add(fs::symlink_metadata(&path)?.len())
                .ok_or(crate::Error("local_checkpoint_ledger_bound"))?;
            require(
                estimated <= 64 * MIB as u64,
                "local_checkpoint_ledger_bound",
            )?;
            let pin = PinnedFile::capture(path, None)?;
            total = total
                .checked_add(pin.captured_bytes() as u64)
                .ok_or(crate::Error("local_checkpoint_ledger_bound"))?;
            require(total <= 64 * MIB as u64, "local_checkpoint_ledger_bound")?;
            files.push(pin);
        }
        let capture = Self {
            root: root.into(),
            workspace: workspace.clone(),
            files,
            directories,
        };
        capture.check()?;
        Ok(capture)
    }
    pub(super) fn check(&self) -> crate::Result<()> {
        for f in &self.files {
            f.check()?;
        }
        for d in &self.directories {
            d.check()?;
        }
        let view = crate::ledger::read(&self.root)?
            .ok_or(crate::Error("local_checkpoint_ledger_absent"))?;
        require(
            view.workspace_id() == self.workspace.workspace_id
                && view.epoch_id() == self.workspace.epoch_id,
            "local_checkpoint_workspace",
        )?;
        for f in &self.files {
            f.check()?;
        }
        for d in &self.directories {
            d.check()?;
        }
        Ok(())
    }
    pub(super) fn identities(&self) -> crate::Result<Vec<(u64, u64)>> {
        let mut ids = self
            .files
            .iter()
            .map(PinnedFile::identity)
            .collect::<crate::Result<Vec<_>>>()?;
        ids.extend(self.directories.iter().map(|d| (d.id.0, d.id.1)));
        Ok(ids)
    }
    pub(super) fn cost(&self) -> (usize, usize) {
        (
            self.files.len(),
            self.files.iter().map(PinnedFile::captured_bytes).sum(),
        )
    }
}
pub(crate) struct Capsule {
    purpose: Purpose,
    proof: ControllerProjection,
    first: store::ReadObservation,
    root: PathBuf,
    identity: FileIdentity,
    workspace: Workspace,
    authority: String,
    batches: Vec<SelectedBatchAuthority>,
    directory: Arc<super::directory::EnrolledJournalDirectory>,
    domain: Arc<AssociationPin>,
    inventory: ReplaceSelection,
    ledger: WorkspaceBindingCapture,
    view: QualifiedBudgetReadView,
    origin: BudgetReadOrigin,
    phase: Arc<Phase>,
    units: Arc<Units>,
    target: t::Target,
    query: ProgressQuery,
    selector_path: PathBuf,
    protected_ids: Vec<(u64, u64)>,
    source: Option<SourceWindow>,
}
struct SourceWindow {
    bundle: Arc<ContributorASourceBundle>,
    material: MaterialWindow,
    original_window: (u64, u64, bool),
    last: Cell<u64>,
    clock: super::captured_sources::ClockPin,
    foreign_clock: Option<super::captured_sources::CapturedClockOwner>,
}
impl Capsule {
    pub(crate) fn proof(&self) -> &ControllerProjection {
        &self.proof
    }
    pub(crate) fn key(&self) -> Arc<WindowKey> {
        self.phase.key.clone()
    }
    pub(crate) fn target(&self) -> &t::Target {
        &self.target
    }
    pub(crate) fn validate(
        &self,
        target: &t::Target,
        guard: &WorkspaceGuard,
        unit: &crate::team_controller::ControlUnit,
    ) -> crate::Result<()> {
        require(
            target.same(&self.target) && std::ptr::eq(unit, self.units.t.as_ref()),
            "local_checkpoint_target",
        )?;
        self.units.check(target)?;
        if let Some(source) = &self.source {
            let resolver = source.bundle.resolver()?;
            let local = ContributorRead {
                capsule: self,
                resolver: &resolver,
            };
            store::validate_contributor_a_projection_read(
                &local,
                &self.proof,
                &self.query,
                &source.material,
                guard,
                &self.units.k,
            )
            .map_err(|_| crate::Error("source_checkpoint_projection"))?;
            source.bundle.validate(&resolver, self.query.now_unix_ms)?;
            source.bundle.captured.authority.validate_resources()?;
            drop(resolver);
        } else {
            store::validate_pending_verify_projection_read(
                self,
                &self.proof,
                &self.query,
                guard,
                &self.units.k,
            )
            .map_err(|_| crate::Error("local_checkpoint_projection"))?;
        }
        require(
            store::reread_matches_read(&self.read_binding(), &self.first, &self.units.k)
                .map_err(|_| crate::Error("local_checkpoint_first_read"))?,
            "local_checkpoint_first_read",
        )?;
        self.inventory.check()?;
        self.ledger.check()?;
        let mut ids = self.inventory.identities()?;
        ids.extend(self.ledger.identities()?);
        ids.extend(self.protected_ids.iter().copied());
        if let Some(source) = &self.source {
            ids.extend(source.bundle.captured.authority.identities()?);
        }
        self.target.validate_resources(&ids)?;
        // This is the last clock boundary. Everything following is pure pins.
        let fresh = if let Some(source) = &self.source {
            Some(source.clock.now_unix_ms()?)
        } else {
            None
        };
        self.units.check(target)?;
        if let (Some(source), Some(fresh)) = (&self.source, fresh) {
            require(
                fresh >= source.last.get(),
                "source_checkpoint_clock_regression",
            )?;
            require(
                source.material.valid_at(fresh),
                "source_checkpoint_material_expired",
            )?;
            self.pure()?;
            source.last.set(fresh);
            return Ok(());
        }
        self.pure()
    }
    fn pure(&self) -> crate::Result<()> {
        require(
            self.purpose
                == (if self.source.is_some() {
                    Purpose::ContributorACheckpoint
                } else {
                    Purpose::ProjectionCheckpoint
                })
                && Arc::ptr_eq(&self.units, &self.phase.units)
                && self.target.same(&self.phase.target)
                && self.origin.matches(&self.phase.origin)
                && self.domain.matches(&self.phase.domain)
                && self.proof.domain.matches(&self.phase.domain)
                && codec::bytes_hash(&encode(&self.query)?) == self.phase.query_hash,
            "local_checkpoint_original_binding",
        )?;
        require(
            self.target.profile().same(self.phase.target.profile()),
            "source_checkpoint_profile",
        )?;
        if let Some(source) = &self.source {
            let original = self
                .phase
                .target
                .profile()
                .source()
                .ok_or(crate::Error("source_checkpoint_profile"))?;
            require(
                Arc::ptr_eq(&source.bundle, original)
                    && source.clock.same(&original.clock)
                    && (
                        source.material.query_at,
                        source.material.valid_through,
                        source.material.bounded,
                    ) == source.original_window
                    && source.material.valid_at(source.last.get()),
                "source_checkpoint_original_tuple",
            )?;
            source.bundle.pure()?;
            require(source.clock.live(), "capture_clock_retired")?;
        }
        self.phase.check()?;
        self.view.require_origin(&self.origin)?;
        self.proof.check()?;
        self.domain.check()
    }
    pub(crate) fn inject(&self, action: t::Action) -> crate::Result<()> {
        use t::Action;
        match action {
            Action::NativeBytes | Action::NativeInode => {
                let path = self.root.join(store::path(1));
                let mut bytes = fs::read(&path)?;
                if action == Action::NativeInode {
                    fs::remove_file(&path)?;
                } else {
                    bytes[0] ^= 1;
                }
                fs::write(path, bytes)?;
            }
            Action::NativeNamespace => {
                fs::create_dir(self.root.join("state/coordination-native-v1/raw-foreign"))?;
            }
            Action::WitnessBytes => {
                let path = self.target.k_owner().join("evidence.json");
                let mut bytes = fs::read(&path)?;
                bytes[0] ^= 1;
                fs::write(path, bytes)?;
            }
            Action::LedgerBytes | Action::LedgerInode => {
                let path = self.root.join(crate::ledger::MARKER);
                let mut bytes = fs::read(&path)?;
                if action == Action::LedgerInode {
                    fs::remove_file(&path)?;
                } else {
                    bytes[0] ^= 1;
                }
                fs::write(path, bytes)?;
            }
            Action::LedgerNamespace => {
                fs::write(
                    self.root
                        .join(crate::ledger::DIRECTORY)
                        .join(&self.workspace.epoch_id)
                        .join("foreign"),
                    b"x",
                )?;
            }
            Action::LedgerManifestBytes
            | Action::LedgerBaselineInode
            | Action::LedgerFrameBytes
            | Action::LedgerFrameInode => {
                let epoch = self
                    .root
                    .join(crate::ledger::DIRECTORY)
                    .join(&self.workspace.epoch_id);
                let path = match action {
                    Action::LedgerManifestBytes => epoch.join("manifest.json"),
                    Action::LedgerBaselineInode => epoch.join("baseline.tasks.bytes"),
                    _ => {
                        let directory = self
                            .ledger
                            .directories
                            .last()
                            .ok_or(crate::Error("local_checkpoint_ledger_roster"))?;
                        let name = directory
                            .names
                            .as_ref()
                            .and_then(|n| n.first())
                            .ok_or(crate::Error("local_checkpoint_ledger_roster"))?;
                        directory.path.join(name)
                    }
                };
                let mut bytes = fs::read(&path)?;
                if matches!(
                    action,
                    Action::LedgerBaselineInode | Action::LedgerFrameInode
                ) {
                    fs::remove_file(&path)?;
                } else {
                    bytes[0] ^= 1;
                }
                fs::write(path, bytes)?;
            }
            Action::Stop => self.units.t.stop().close(),
            Action::Expire => {
                while std::time::Instant::now() < self.units.t.deadline() {
                    thread::sleep(
                        self.units
                            .t
                            .deadline()
                            .saturating_duration_since(std::time::Instant::now()),
                    );
                }
            }
            Action::RetirePhase => self.phase.revoke(),
            Action::DomainLoss => {
                fs::rename(
                    &self.selector_path,
                    self.selector_path.with_extension("lost"),
                )?;
            }
            Action::WriteAlias => self.target.inject_write_alias()?,
            Action::Panic => panic!("controlled parent checkpoint unwind"),
        }
        Ok(())
    }
    pub(crate) fn source_last(&self) -> Option<u64> {
        self.source.as_ref().map(|s| s.last.get())
    }
    pub(crate) fn source_summary(&self) -> Option<serde_json::Value> {
        self.source.as_ref().map(|s|serde_json::json!({"row":self.proof.progress().rows.first(),"query_at":s.material.query_at,
            "valid_through":s.material.valid_through,"bounded":s.material.bounded,"last_sample":s.last.get(),
            "manifest_ref":s.bundle.captured.resolved.manifest_ref(),"check_ref":s.bundle.captured.check.reference(),"counters":s.bundle.counts()}))
    }
}
struct ContributorRead<'a> {
    capsule: &'a Capsule,
    resolver: &'a crate::native_sources::SourceResolver,
}
impl HistoricalReadSource for ContributorRead<'_> {
    fn read_binding(&self) -> NativeReadBinding<'_> {
        self.capsule.read_binding()
    }
    fn admit(&self, b: &EffectBudget) -> NativeResult<Arc<AssociationPin>> {
        self.capsule.admit(b)
    }
    fn authorize_read(&self) -> crate::Result<()> {
        self.capsule.authorize_read()
    }
    fn validate_binding(&self, g: &WorkspaceGuard) -> crate::Result<()> {
        self.capsule.validate_binding(g)
    }
    fn accounting(&self, g: &WorkspaceGuard) -> crate::Result<BudgetInventory> {
        self.capsule.accounting(g)
    }
    fn inventory(
        &self,
        g: &WorkspaceGuard,
        h: &store::History,
        b: &EffectBudget,
    ) -> NativeResult<Vec<u64>> {
        self.capsule.inventory(g, h, b)
    }
    fn check_final(&self) -> crate::Result<()> {
        self.capsule.pure()
    }
}
impl store::ContributorProjectionReadSource for ContributorRead<'_> {
    fn authorize_contributor_projection(
        &self,
        p: &ControllerProjection,
        q: &ProgressQuery,
        w: &MaterialWindow,
        b: &EffectBudget,
    ) -> crate::Result<()> {
        let c = self.capsule;
        let source = c
            .source
            .as_ref()
            .ok_or(crate::Error("source_checkpoint_profile"))?;
        require(
            std::ptr::eq(p, &c.proof)
                && std::ptr::eq(w, &source.material)
                && std::ptr::eq(b, c.units.k.as_ref())
                && *q == c.query,
            "source_checkpoint_binding",
        )?;
        c.pure()
    }
    fn original_contributor_sources(
        &self,
        _: &store::History,
        q: &ProgressQuery,
    ) -> crate::Result<SelectedSources<'_>> {
        require(*q == self.capsule.query, "source_checkpoint_query")?;
        let source = self
            .capsule
            .source
            .as_ref()
            .ok_or(crate::Error("source_checkpoint_profile"))?;
        Ok(source.bundle.selected(self.resolver))
    }
}
fn uncertain(_: crate::Error) -> Error {
    Error::new(Reason::StorageUncertain)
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
    fn admit(&self, budget: &EffectBudget) -> NativeResult<Arc<AssociationPin>> {
        require(
            std::ptr::eq(budget, self.units.k.as_ref()),
            "local_checkpoint_unit",
        )
        .map_err(uncertain)?;
        self.domain.admit().map_err(uncertain)?;
        self.pure().map_err(uncertain)?;
        Ok(self.domain.clone())
    }
    fn authorize_read(&self) -> crate::Result<()> {
        self.pure()
    }
    fn validate_binding(&self, guard: &WorkspaceGuard) -> crate::Result<()> {
        self.read_binding().validate(guard)?;
        self.inventory.check()
    }
    fn accounting(&self, guard: &WorkspaceGuard) -> crate::Result<BudgetInventory> {
        self.view.require_origin(&self.origin)?;
        self.view.inventory(guard)
    }
    fn inventory(
        &self,
        guard: &WorkspaceGuard,
        h: &store::History,
        _: &EffectBudget,
    ) -> NativeResult<Vec<u64>> {
        let actual = self.accounting(guard).map_err(uncertain)?;
        store::validate_read_inventory(&self.read_binding(), h, actual, |r, a| {
            self.inventory.verify(r, a)
        })
    }
    fn check_final(&self) -> crate::Result<()> {
        self.pure()
    }
}
impl store::PendingVerifyProjectionReadSource for Capsule {
    fn authorize_pending_verify_projection(
        &self,
        proof: &ControllerProjection,
        query: &ProgressQuery,
        budget: &EffectBudget,
    ) -> crate::Result<()> {
        require(
            std::ptr::eq(proof, &self.proof)
                && std::ptr::eq(budget, self.units.k.as_ref())
                && encode(query)? == encode(&self.query)?
                && self.query == self.target.query(),
            "local_checkpoint_projection_binding",
        )?;
        self.units.check(&self.target)?;
        self.pure()
    }
}
#[derive(Default)]
pub(crate) struct Probe {
    pub source_evaluated: AtomicBool,
    pub source_pregrant: AtomicBool,
    pub source_actor_sample: AtomicU64,
    pub owner_capture_started: AtomicBool,
    pub owner_records_captured: AtomicBool,
    pub projection_started: AtomicBool,
    pub granted: AtomicBool,
    pub retired: AtomicBool,
    pub frozen: AtomicBool,
    pub released: AtomicBool,
    pub early_release: AtomicBool,
    pub joined: AtomicBool,
    pub consumed: AtomicBool,
    pub replay_rejected: AtomicBool,
    pub actor_panicked: AtomicBool,
}
pub(crate) struct ActorReport {
    pub qualified: bool,
    pub k_files: usize,
    pub ledger_files: usize,
    pub k_bytes: usize,
    pub ledger_bytes: usize,
    pub protected_aliases: usize,
}
struct Retirement {
    key: Arc<WindowKey>,
    qualified: Option<t::QualifiedClose>,
}
enum GrantMessage {
    SourceReady,
    Grant(Box<Capsule>),
}
pub(crate) struct Lease {
    capsule: Option<Capsule>,
    retirement: Option<mpsc::SyncSender<Retirement>>,
    actor: Option<JoinHandle<crate::Result<ActorReport>>>,
    key: Arc<WindowKey>,
    pub probe: Arc<Probe>,
}
impl Lease {
    pub(crate) fn capsule(&self) -> &Capsule {
        self.capsule.as_ref().unwrap()
    }
    pub(crate) fn tamper(&mut self, tamper: Tamper) -> crate::Result<()> {
        let c = self.capsule.as_mut().unwrap();
        match tamper {
            Tamper::Query => c.query.max_age_ms = c.query.max_age_ms.saturating_sub(1),
            Tamper::Purpose => c.purpose = Purpose::HistoricalLineage,
            Tamper::Unit => {
                c.units = Arc::new(Units {
                    t: c.units.t.clone(),
                    k: Arc::new(EffectBudget::controlled(
                        c.units.k.absolute_deadline(),
                        c.units.k.original_stop(),
                    )?),
                })
            }
            Tamper::Origin => {
                // Explicit foreign-origin negative, never a replacement reader allocator.
                let guard = c.units.k.guard(&c.root)?;
                let foreign =
                    ArtifactBudget::provision_inventory(&guard, c.view.inventory(&guard)?)?;
                c.origin = foreign.read_origin()?;
            }
            Tamper::SourceWindow => {
                c.source
                    .as_mut()
                    .ok_or(crate::Error("source_checkpoint_profile"))?
                    .material
                    .bounded = false
            }
            Tamper::SourceHorizon => {
                c.source
                    .as_mut()
                    .ok_or(crate::Error("source_checkpoint_profile"))?
                    .material
                    .valid_through = SAFE
            }
            Tamper::SourceClock => {
                let (owner, _) = super::captured_sources::CapturedClockOwner::original();
                let source = c
                    .source
                    .as_mut()
                    .ok_or(crate::Error("source_checkpoint_profile"))?;
                source.clock = owner.pin();
                source.foreign_clock = Some(owner);
            }
        }
        Ok(())
    }
    pub(crate) fn substitute_source(
        &mut self,
        bundle: Arc<ContributorASourceBundle>,
    ) -> crate::Result<()> {
        self.capsule
            .as_mut()
            .unwrap()
            .source
            .as_mut()
            .ok_or(crate::Error("source_checkpoint_profile"))?
            .bundle = bundle;
        Ok(())
    }
    fn retire(&mut self, close: Option<t::QualifiedClose>) {
        drop(self.capsule.take()); // No guard/proof/context/FD aliases survive this.
        self.probe.retired.store(true, Ordering::Release);
        if let Some(tx) = self.retirement.take() {
            let _ = tx.try_send(Retirement {
                key: self.key.clone(),
                qualified: close,
            });
        }
    }
    pub(crate) fn finish(mut self, close: Option<t::QualifiedClose>) -> crate::Result<ActorReport> {
        self.retire(close);
        let result = self
            .actor
            .take()
            .unwrap()
            .join()
            .map_err(|_| crate::Error("local_checkpoint_actor_panicked"))?;
        self.probe.joined.store(true, Ordering::Release);
        result
    }
}
impl Drop for Lease {
    fn drop(&mut self) {
        self.retire(None);
        if let Some(actor) = self.actor.take() {
            let _ = actor.join();
            self.probe.joined.store(true, Ordering::Release);
        }
    }
}
pub(crate) fn spawn<F: ActorFactory>(
    factory: F,
    target: t::Target,
    panic_after_grant: bool,
    probe: Arc<Probe>,
) -> crate::Result<Lease> {
    spawn_inner(factory, target, panic_after_grant, probe, None, None)
}
pub(crate) fn spawn_source<F: ActorFactory>(
    factory: F,
    parent: &t::ParentTarget,
    pregrant: Option<SourceFault>,
    panic_after_grant: bool,
    probe: Arc<Probe>,
) -> crate::Result<Lease> {
    spawn_inner(
        factory,
        parent.target().clone(),
        panic_after_grant,
        probe,
        Some(parent),
        pregrant,
    )
}
fn spawn_inner<F: ActorFactory>(
    factory: F,
    target: t::Target,
    panic_after_grant: bool,
    probe: Arc<Probe>,
    parent: Option<&t::ParentTarget>,
    pregrant: Option<SourceFault>,
) -> crate::Result<Lease> {
    let (tx, rx) = mpsc::sync_channel(1);
    let (resume_tx, resume_rx) = if target.profile().source().is_some() {
        let (tx, rx) = mpsc::sync_channel(1);
        (Some(tx), Some(rx))
    } else {
        (None, None)
    };
    let (retire_tx, retire_rx) = mpsc::sync_channel::<Retirement>(1);
    let actor_probe = probe.clone();
    let actor = thread::spawn(move || -> crate::Result<ActorReport> {
        let _timing = ControlledUnitTiming::start("projection_checkpoint_actor", "pending-verify");
        target.unit().check()?;
        factory.authorize_target(&target)?;
        let units = Units::original(&target)?;
        let state = factory.construct(&units)?;
        let caller = state.engine.caller();
        require(
            state.protected_ids.len() <= 64,
            "local_checkpoint_protected_roster_bound",
        )?;
        require(
            caller.root.as_path() == target.root()
                && &caller.workspace == target.workspace()
                && state.owner_directory.as_path() == target.k_owner(),
            "local_checkpoint_actor_target",
        )?;
        require(
            state
                .budget
                .read_origin()?
                .matches(&caller.budget.read_origin()?),
            "local_checkpoint_actual_allocator",
        )?;
        for store in &state.stores {
            store.borrow().require_budget(&state.budget)?;
        }
        let guard = units.k.guard(&caller.root)?;
        let stores = state
            .stores
            .iter()
            .map(|s| {
                s.try_borrow()
                    .map_err(|_| crate::Error("local_checkpoint_store_busy"))
            })
            .collect::<crate::Result<Vec<_>>>()?;
        let frozen = state.budget.freeze_read(&guard)?;
        require(
            state.budget.probe_mutable_borrow().is_err(),
            "local_checkpoint_not_frozen",
        )?;
        actor_probe
            .owner_capture_started
            .store(true, Ordering::Release);
        let catalog_pin = PinnedFile::capture_limited(
            state.owner_directory.join("catalog.json"),
            None,
            OWNER_RECORD_LIMIT,
        )
        .map_err(|_| crate::Error("local_checkpoint_owner_record"))?;
        let evidence_pin = PinnedFile::capture_limited(
            state.owner_directory.join("evidence.json"),
            None,
            OWNER_RECORD_LIMIT,
        )
        .map_err(|_| crate::Error("local_checkpoint_owner_record"))?;
        actor_probe
            .owner_records_captured
            .store(true, Ordering::Release);
        let catalog = catalog_pin.json()?;
        let evidence = evidence_pin.json()?;
        require(
            catalog["artifacts"].as_array().is_some_and(Vec::is_empty)
                && catalog["raw_selection"].is_null()
                && catalog["raw_selections"]
                    .as_array()
                    .is_none_or(Vec::is_empty)
                && evidence["artifacts"].as_array().is_some_and(Vec::is_empty)
                && evidence["frames"].as_array().is_some_and(|f| f.len() == 4)
                && evidence["raw_publication"].is_null()
                && evidence["raw_publications"]
                    .as_array()
                    .is_none_or(Vec::is_empty),
            "local_checkpoint_inventory_profile",
        )?;
        let inventory = ReplaceSelection::capture_pinned(
            &caller.root,
            &state.owner_directory,
            catalog,
            evidence,
            [catalog_pin, evidence_pin],
        )?;
        let ledger = WorkspaceBindingCapture::capture(&caller.root, &caller.workspace)?;
        let ledger_files = ledger.files.len();
        let ledger_bytes = ledger.files.iter().map(PinnedFile::captured_bytes).sum();
        let (k_files, k_bytes) = inventory.capture_cost();
        require(k_files == 6, "local_checkpoint_k_roster")?;
        let origin = state.budget.read_origin()?;
        let directory = caller
            .journal_directory
            .as_ref()
            .ok_or(crate::Error("local_checkpoint_directory"))?
            .clone();
        let root = caller.root.clone();
        let identity = caller.root_identity.clone();
        let workspace = caller.workspace.clone();
        let authority = caller.authority.clone();
        let batches = caller.batches.clone();
        let domain = caller.domain.admit()?;
        drop(guard); // The canonical projection acquires its own ONE local guard.
        let query = target.query();
        actor_probe
            .projection_started
            .store(true, Ordering::Release);
        let (proof, first, source) = if let Some(bundle) = target.profile().source() {
            let resolver = bundle.resolver()?;
            let selected = bundle.selected(&resolver);
            let (proof, first, material) = state
                .engine
                .controller_contributor_a_projection_observed(&query, &selected, &units.k)
                .map_err(|_| crate::Error("source_checkpoint_canonical_ineligible"))?;
            store::require_contributor_a_projection_eligible(&proof, &query, &material, &selected)
                .map_err(|_| crate::Error("source_checkpoint_canonical_ineligible"))?;
            actor_probe.source_evaluated.store(true, Ordering::Release);
            tx.try_send(GrantMessage::SourceReady)
                .map_err(|_| crate::Error("source_checkpoint_receiver_closed"))?;
            loop {
                units.check(&target)?;
                match resume_rx
                    .as_ref()
                    .ok_or(crate::Error("source_checkpoint_resume_missing"))?
                    .recv_timeout(Duration::from_millis(10))
                {
                    Ok(()) => break,
                    Err(mpsc::RecvTimeoutError::Timeout) => (),
                    Err(_) => return Err(crate::Error("source_checkpoint_resume_closed")),
                }
            }
            let clock = bundle.clock.clone();
            (
                proof,
                first,
                Some(SourceWindow {
                    original_window: (material.query_at, material.valid_through, material.bounded),
                    bundle: bundle.clone(),
                    material,
                    last: Cell::new(query.now_unix_ms),
                    clock,
                    foreign_clock: None,
                }),
            )
        } else {
            let (proof, first) = state
                .engine
                .controller_pending_verify_projection_observed(&query, &units.k)
                .map_err(|_| crate::Error("local_checkpoint_unsupported_history"))?;
            (proof, first, None)
        };
        let phase = Arc::new(Phase {
            key: Arc::new(WindowKey { _private: () }),
            live: AtomicBool::new(true),
            retired: AtomicBool::new(false),
            consumed: AtomicBool::new(false),
            units: units.clone(),
            origin: state.budget.read_origin()?,
            target: target.clone(),
            domain: domain.clone(),
            query_hash: codec::bytes_hash(&encode(&query)?),
        });
        let capsule = Capsule {
            purpose: if source.is_some() {
                Purpose::ContributorACheckpoint
            } else {
                Purpose::ProjectionCheckpoint
            },
            proof,
            first,
            root,
            identity,
            workspace,
            authority,
            batches,
            directory,
            domain,
            inventory,
            ledger,
            view: frozen.read_view(),
            origin,
            phase: phase.clone(),
            units: units.clone(),
            target: target.clone(),
            query,
            selector_path: state.selection.selected_path().into(),
            protected_ids: state.protected_ids.clone(),
            source,
        };
        let guard = units.k.guard(&capsule.root)?;
        capsule.validate(&target, &guard, &units.t)?;
        if let Some(last) = capsule.source_last() {
            actor_probe.source_pregrant.store(true, Ordering::Release);
            actor_probe
                .source_actor_sample
                .store(last, Ordering::Release);
        }
        drop(guard);
        actor_probe.frozen.store(true, Ordering::Release);
        tx.try_send(GrantMessage::Grant(Box::new(capsule)))
            .map_err(|_| crate::Error("local_checkpoint_receiver_closed"))?;
        actor_probe.granted.store(true, Ordering::Release);
        // Contain actor panic INSIDE the freeze lifetime. Parent aliases must
        // retire even when this actor's normal success path has failed.
        let waiting = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            if panic_after_grant {
                panic!("controlled actor panic after capsule grant");
            }
        }));
        if waiting.is_err() {
            phase.revoke();
            actor_probe.actor_panicked.store(true, Ordering::Release);
        }
        let retirement = loop {
            if units.check(&target).is_err() {
                phase.revoke();
            }
            match retire_rx.recv_timeout(Duration::from_millis(10)) {
                Ok(retirement) => break retirement,
                Err(mpsc::RecvTimeoutError::Timeout) => (),
                // Only Lease owns this endpoint, and its Drop retires all aliases
                // before closure. Disconnection is terminal, never success.
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    phase.revoke();
                    return Err(crate::Error("local_checkpoint_retirement_disconnected"));
                }
            }
        };
        require(
            Arc::ptr_eq(&retirement.key, &phase.key),
            "local_checkpoint_retirement",
        )?;
        phase.retired.store(true, Ordering::Release);
        let consume = |close: &t::QualifiedClose| -> crate::Result<()> {
            require(
                close.matches(&target, &phase.key),
                "local_checkpoint_completion_binding",
            )?;
            require(
                !phase.consumed.load(Ordering::Acquire),
                "local_checkpoint_completion_reused",
            )?;
            units.check(&target)?;
            phase.check()?;
            phase.domain.check()?;
            if let Some(bundle) = target.profile().source() {
                bundle.pure()?;
            }
            frozen.read_view().require_origin(&phase.origin)?;
            require(
                phase
                    .consumed
                    .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                    .is_ok(),
                "local_checkpoint_completion_reused",
            )
        };
        let qualified = waiting.is_ok()
            && retirement
                .qualified
                .as_ref()
                .is_some_and(|c| consume(c).is_ok());
        if qualified {
            actor_probe.replay_rejected.store(
                retirement.qualified.as_ref().is_some_and(|c| {
                    consume(c)
                        .err()
                        .is_some_and(|e| e.code() == "local_checkpoint_completion_reused")
                }),
                Ordering::Release,
            );
        }
        actor_probe.consumed.store(qualified, Ordering::Release);
        phase.revoke();
        actor_probe.early_release.store(
            !actor_probe.retired.load(Ordering::Acquire),
            Ordering::Release,
        );
        drop(frozen);
        drop(stores);
        require(
            state.budget.probe_mutable_borrow().is_ok(),
            "local_checkpoint_freeze_leaked",
        )?;
        actor_probe.released.store(true, Ordering::Release);
        drop(state.selection);
        Ok(ActorReport {
            qualified,
            k_files,
            ledger_files,
            k_bytes,
            ledger_bytes,
            protected_aliases: state.protected_ids.len(),
        })
    });
    // Never abandon an owned actor on setup failure. Before grant it has no
    // receiver aliases; after grant the capsule is owned here and retired by Lease.
    loop {
        match rx.recv_timeout(Duration::from_millis(10)) {
            Ok(GrantMessage::SourceReady) => {
                let action = parent
                    .ok_or(crate::Error("source_checkpoint_parent_missing"))
                    .and_then(|p| pregrant.map_or(Ok(()), |f| p.apply_source_fault(f)));
                if let Err(error) = action {
                    drop(resume_tx);
                    drop(rx);
                    drop(retire_tx);
                    let _ = actor.join();
                    return Err(error);
                }
                if resume_tx.as_ref().is_none_or(|tx| tx.try_send(()).is_err()) {
                    drop(rx);
                    drop(retire_tx);
                    let _ = actor.join();
                    return Err(crate::Error("source_checkpoint_resume_closed"));
                }
            }
            Ok(GrantMessage::Grant(capsule)) => {
                return Ok(Lease {
                    key: capsule.key(),
                    capsule: Some(*capsule),
                    retirement: Some(retire_tx),
                    actor: Some(actor),
                    probe,
                });
            }
            Err(mpsc::RecvTimeoutError::Timeout) => (),
            Err(_) => {
                drop(rx);
                drop(retire_tx);
                let result = actor
                    .join()
                    .map_err(|_| crate::Error("local_checkpoint_actor_panicked"))?;
                return Err(result
                    .err()
                    .unwrap_or(crate::Error("local_checkpoint_capsule_missing")));
            }
        }
    }
}

pub(crate) fn type_properties() {
    fn send<T: Send>() {}
    send::<Capsule>();
    send::<store::ReadObservation>();
    send::<Units>();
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
    let _ = <Capsule as NotData<_>>::prove;
    let _ = <t::QualifiedClose as NotData<_>>::prove;
}
