//! One qualified actual T linked-history load. K backing is freshly constructed
//! actor-local; the receiver gets owned pins/view, never a Caller/Rc allocator.
use super::{
    authority_domain::{AssociationPin, TrustedBootstrapSelection},
    controller::*,
    historical_read_context::{ControlledUnitTiming, PinnedFile, ReplaceSelection},
    local_checkpoint::{DirectoryPin, WorkspaceBindingCapture},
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
    team_controller::linked_history as t,
};
use std::{
    cell::RefCell,
    fs,
    path::PathBuf,
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc,
    },
    thread::{self, JoinHandle},
    time::Duration,
};
pub(crate) trait Factory: Send + 'static {
    fn construct(self, setup: &t::SetupUnits) -> crate::Result<State>;
}
pub(crate) fn original_budget(
    unit: &Arc<crate::team_controller::ControlUnit>,
) -> crate::Result<Arc<EffectBudget>> {
    let budget = Arc::new(EffectBudget::controlled(
        unit.deadline(),
        unit.stop().flag(),
    )?);
    unit.bind_controlled_native_budget(budget.clone())?;
    Ok(budget)
}
pub(crate) struct State {
    pub writes: Arc<AtomicUsize>,
    pub root: PathBuf,
    pub inventory: PathBuf,
    pub owner: PathBuf,
    pub engine: Rc<RefCell<NativeCoordination>>,
    pub budget: ArtifactBudget,
    pub registry: Rc<ControllerSelectionGeneration>,
    pub selection: TrustedBootstrapSelection,
    pub scope: LinkedSelectionScope,
    pub plans: t::Plans,
    pub request: crate::team_controller::LinkedSelectionRequest,
    pub port: Box<dyn crate::team_controller::CoordinationPort>,
    pub stores: Vec<Rc<RefCell<ArtifactStore>>>,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum At {
    Callback,
    AfterConsumer,
    Tail,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Change {
    KBytes,
    KInode,
    KNamespace,
    OwnerBytes,
    LedgerBytes,
    LedgerInode,
    LedgerNamespace,
    TBytes,
    TInode,
    TNamespace,
    LogBytes,
    Generation,
    Issuer,
    Stop,
    Expire,
    Phase,
    Panic,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Fault {
    None,
    Drift(At, Change),
    Skip,
    Repeat,
    Swallow,
    ErrorAfterConsumer,
    WrongUnit,
    WrongOrigin,
    ForeignEdge,
    DropCompletion,
    LateCompletion,
}
pub(crate) struct PhaseKey {
    _private: (),
}
struct Phase {
    key: Arc<PhaseKey>,
    live: AtomicBool,
    consumed: AtomicBool,
    units: Arc<t::Units>,
    target: Arc<t::LinkedReadKey>,
}
#[derive(Default)]
pub(crate) struct Probe {
    pub grant: AtomicBool,
    pub retired: AtomicBool,
    pub released: AtomicBool,
    pub early_release: AtomicBool,
    pub joined: AtomicBool,
    pub frozen: AtomicBool,
    pub consumed: AtomicBool,
    pub callback: AtomicUsize,
    pub consumer_ok: AtomicUsize,
    pub fault_hit: AtomicBool,
    pub loads: AtomicUsize,
    pub load_completed: AtomicBool,
    pub actor_panicked: AtomicBool,
    pub replay_rejected: AtomicBool,
}
struct ReadSet {
    files: Vec<PinnedFile>,
    directories: Vec<DirectoryPin>,
}
impl ReadSet {
    fn capture(selection: &t::LinkedReadSelection) -> crate::Result<Self> {
        require(selection.paths().len() == 11, "linked_read_t_roster")?;
        let mut files = Vec::new();
        let mut total = 0;
        for path in selection.paths() {
            let limit = if path.file_name().is_some_and(|n| n == "ownership.log") {
                16 * MIB
            } else {
                MIB
            };
            let pin = PinnedFile::capture_limited(path.clone(), None, limit)?;
            total += pin.captured_bytes();
            require(total <= 32 * MIB, "linked_read_t_bytes")?;
            files.push(pin);
        }
        let directories = vec![
            DirectoryPin::capture(selection.root().join("state/team-controller-v1"), true)?,
            DirectoryPin::capture(selection.inventory().into(), true)?,
        ];
        Ok(Self { files, directories })
    }
    fn check(&self) -> crate::Result<()> {
        for f in &self.files {
            f.check()?;
        }
        for d in &self.directories {
            d.check()?;
        }
        Ok(())
    }
    fn bytes(&self) -> usize {
        self.files.iter().map(PinnedFile::captured_bytes).sum()
    }
}
struct Capsule {
    writes: Arc<AtomicUsize>,
    writes_before: usize,
    root: PathBuf,
    identity: FileIdentity,
    workspace: Workspace,
    authority: String,
    batches: Vec<SelectedBatchAuthority>,
    directory: Arc<super::directory::EnrolledJournalDirectory>,
    domain: Arc<AssociationPin>,
    registry: ControllerSelectionRevocation,
    scope: LinkedSelectionScope,
    first: Option<store::ReadObservation>,
    inventory: ReplaceSelection,
    ledger: WorkspaceBindingCapture,
    t: ReadSet,
    view: QualifiedBudgetReadView,
    origin: BudgetReadOrigin,
    phase: Arc<Phase>,
    units: Arc<t::Units>,
    target: Arc<t::LinkedReadKey>,
    selector: PathBuf,
    owner: PathBuf,
    t_inventory_path: PathBuf,
}
pub(crate) struct Context {
    capsule: Capsule,
    binding: RefCell<Option<t::Binding>>,
    probe: Arc<Probe>,
    fault: Fault,
    foreign_origin: Option<BudgetReadOrigin>,
}
impl Context {
    pub(crate) fn units(&self) -> &Arc<t::Units> {
        &self.capsule.units
    }
    pub(crate) fn phase_key(&self) -> Arc<PhaseKey> {
        self.capsule.phase.key.clone()
    }
    pub(crate) fn arm(&self, binding: t::Binding) -> crate::Result<()> {
        require(self.binding.borrow().is_none(), "linked_read_already_armed")?;
        binding.check(&self.capsule.target, None)?;
        *self.binding.borrow_mut() = Some(binding);
        Ok(())
    }
    pub(crate) fn calls(&self) -> usize {
        self.probe.callback.load(Ordering::Acquire)
    }
    pub(crate) fn loads(&self) -> usize {
        self.probe.loads.load(Ordering::Acquire)
    }
    pub(crate) fn write_delta(&self) -> usize {
        self.capsule
            .writes
            .load(Ordering::Acquire)
            .saturating_sub(self.capsule.writes_before)
    }
    pub(crate) fn note_load(&self) {
        self.probe.loads.fetch_add(1, Ordering::AcqRel);
    }
    pub(crate) fn pure(&self) -> crate::Result<()> {
        let c = &self.capsule;
        require(
            c.phase.live.load(Ordering::Acquire)
                && Arc::ptr_eq(&c.units, &c.phase.units)
                && Arc::ptr_eq(&c.target, &c.phase.target),
            "linked_read_phase_or_target",
        )?;
        c.registry
            .live()
            .then_some(())
            .ok_or(crate::Error("linked_read_registry_retired"))?;
        c.view.require_origin(&c.origin)?;
        c.domain.check()?;
        if let Some(foreign) = &self.foreign_origin {
            c.view.require_origin(foreign)?;
        }
        Ok(())
    }
    pub(crate) fn check_resources(&self, guard: &WorkspaceGuard) -> crate::Result<()> {
        let c = &self.capsule;
        c.units.check(&c.units.t)?;
        self.pure()?;
        c.domain.admit()?;
        self.read_binding().validate(guard)?;
        require(
            store::reread_matches_read(
                &self.read_binding(),
                c.first
                    .as_ref()
                    .ok_or(crate::Error("linked_read_first_missing"))?,
                &c.units.k,
            )
            .map_err(|_| crate::Error("linked_read_first"))?,
            "linked_read_first",
        )?;
        c.inventory.check()?;
        c.ledger.check()?;
        c.t.check()?;
        c.units.check(&c.units.t)?;
        self.pure()
    }
    fn inject(&self, at: At) -> crate::Result<()> {
        let Fault::Drift(target, change) = self.fault else {
            return Ok(());
        };
        if at != target {
            return Ok(());
        }
        let c = &self.capsule;
        match change {
            Change::KBytes
            | Change::KInode
            | Change::OwnerBytes
            | Change::LedgerBytes
            | Change::LedgerInode
            | Change::TBytes
            | Change::TInode
            | Change::LogBytes => {
                let path = match change {
                    Change::OwnerBytes => c.owner.join("evidence.json"),
                    Change::LedgerBytes | Change::LedgerInode => c.root.join(crate::ledger::MARKER),
                    Change::TBytes | Change::TInode => {
                        c.root.join("state/team-controller-v1/000001.json")
                    }
                    Change::LogBytes => c.t_inventory_path.join("ownership.log"),
                    _ => c.root.join(store::path(1)),
                };
                let mut bytes = fs::read(&path)?;
                if matches!(
                    change,
                    Change::KInode | Change::LedgerInode | Change::TInode
                ) {
                    fs::rename(&path, path.with_extension("original"))?;
                } else {
                    bytes[0] ^= 1;
                }
                fs::write(path, bytes)?;
            }
            Change::KNamespace => {
                fs::create_dir(c.root.join("state/coordination-native-v1/raw-foreign"))?
            }
            Change::TNamespace => fs::write(c.root.join("state/team-controller-v1/foreign"), b"x")?,
            Change::LedgerNamespace => fs::write(
                c.root
                    .join(crate::ledger::DIRECTORY)
                    .join(&c.workspace.epoch_id)
                    .join("foreign"),
                b"x",
            )?,
            Change::Generation => c.registry.invalidate(),
            Change::Issuer => fs::rename(&c.selector, c.selector.with_extension("retired"))?,
            Change::Stop => c.units.t.stop().close(),
            Change::Expire => {
                while std::time::Instant::now() < c.units.t.deadline() {
                    thread::sleep(
                        c.units
                            .t
                            .deadline()
                            .saturating_duration_since(std::time::Instant::now()),
                    );
                }
            }
            Change::Phase => c.phase.live.store(false, Ordering::Release),
            Change::Panic => {
                self.probe.fault_hit.store(true, Ordering::Release);
                panic!("controlled parent linked read unwind");
            }
        }
        self.probe.fault_hit.store(true, Ordering::Release);
        Ok(())
    }
    pub(crate) fn inject_tail(&self, _: Fault) -> crate::Result<()> {
        self.probe.load_completed.store(true, Ordering::Release);
        self.inject(At::Tail)
    }
}
fn uncertain(_: crate::Error) -> Error {
    Error::new(Reason::StorageUncertain)
}
impl HistoricalReadSource for Context {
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
    fn admit(&self, b: &EffectBudget) -> NativeResult<Arc<AssociationPin>> {
        require(
            std::ptr::eq(b, self.capsule.units.k.as_ref()),
            "linked_read_unit",
        )
        .map_err(uncertain)?;
        self.pure().map_err(uncertain)?;
        self.capsule.domain.admit().map_err(uncertain)?;
        Ok(self.capsule.domain.clone())
    }
    fn authorize_read(&self) -> crate::Result<()> {
        self.pure()
    }
    fn validate_binding(&self, g: &WorkspaceGuard) -> crate::Result<()> {
        self.read_binding().validate(g)?;
        self.capsule.inventory.check()
    }
    fn accounting(&self, g: &WorkspaceGuard) -> crate::Result<BudgetInventory> {
        self.capsule.view.inventory(g)
    }
    fn inventory(
        &self,
        g: &WorkspaceGuard,
        h: &store::History,
        _: &EffectBudget,
    ) -> NativeResult<Vec<u64>> {
        let a = self.accounting(g).map_err(uncertain)?;
        store::validate_read_inventory(&self.read_binding(), h, a, |r, a| {
            self.capsule.inventory.verify(r, a)
        })
    }
    fn check_final(&self) -> crate::Result<()> {
        self.pure()
    }
}
impl crate::team_controller::LinkedHistorySource for Context {
    fn history(
        &self,
        _: &crate::team_controller::SelectedPlanLineage,
        _: &WorkspaceGuard,
        _: &crate::team_controller::ControlUnit,
    ) -> crate::Result<LinkedSelectionProof> {
        Err(crate::Error("linked_read_raw_proof_denied"))
    }
    fn history_settlement(
        &self,
        e: &crate::team_controller::SelectedPlanLineage,
        g: &WorkspaceGuard,
        u: &crate::team_controller::ControlUnit,
    ) -> crate::Result<LinkedSelectionProof> {
        self.history(e, g, u)
    }
    fn with_history_settlement(
        &self,
        _: &crate::team_controller::SelectedPlanLineage,
        _: &WorkspaceGuard,
        _: &crate::team_controller::ControlUnit,
        _: &mut dyn FnMut(&LinkedSelectionProof) -> crate::Result<()>,
    ) -> crate::Result<()> {
        Err(crate::Error("linked_read_settlement_denied"))
    }
    fn with_history(
        &self,
        edge: &crate::team_controller::SelectedPlanLineage,
        guard: &WorkspaceGuard,
        unit: &crate::team_controller::ControlUnit,
        consume: &mut dyn FnMut(&LinkedSelectionProof) -> crate::Result<()>,
    ) -> crate::Result<()> {
        self.probe.callback.fetch_add(1, Ordering::AcqRel);
        self.capsule.units.check(unit)?;
        self.pure()?;
        self.binding
            .borrow()
            .as_ref()
            .ok_or(crate::Error("linked_read_unarmed"))?
            .check(&self.capsule.target, Some(edge))?;
        edge.matches_scope(&self.capsule.scope)?;
        if self.fault == Fault::Skip {
            self.probe.fault_hit.store(true, Ordering::Release);
            return Ok(());
        }
        if self.fault == Fault::ForeignEdge {
            return self
                .binding
                .borrow()
                .as_ref()
                .unwrap()
                .check_foreign(&self.capsule.target, edge);
        }
        self.inject(At::Callback)?;
        let (proof, _later) = linked_historical_observed_guarded(
            self,
            self.capsule.scope.clone(),
            10,
            &self.capsule.units.k,
            guard,
        )
        .map_err(|_| crate::Error("linked_read_callback_history"))?;
        if self.fault == Fault::Swallow {
            fs::rename(
                &self.capsule.selector,
                self.capsule.selector.with_extension("retired"),
            )?;
            let failed = consume(&proof);
            require(failed.is_err(), "linked_read_expected_consumer_error")?;
            self.probe.fault_hit.store(true, Ordering::Release);
            return Ok(());
        }
        consume(&proof)?;
        self.probe.consumer_ok.fetch_add(1, Ordering::AcqRel);
        if self.fault == Fault::Repeat {
            let _ = consume(&proof);
            self.probe.fault_hit.store(true, Ordering::Release);
            return Ok(());
        }
        if self.fault == Fault::ErrorAfterConsumer {
            self.probe.fault_hit.store(true, Ordering::Release);
            return Err(crate::Error("linked_read_source_after_consumer"));
        }
        self.inject(At::AfterConsumer)?;
        self.check_resources(guard)?;
        proof.check_domain()
    }
}
struct Retirement {
    key: Arc<PhaseKey>,
    close: Option<t::Close>,
}
pub(crate) struct Lease {
    context: Option<Rc<Context>>,
    selection: Option<t::LinkedReadSelection>,
    sender: Option<mpsc::SyncSender<Retirement>>,
    actor: Option<JoinHandle<crate::Result<()>>>,
    probe: Arc<Probe>,
    key: Arc<PhaseKey>,
    setup: serde_json::Value,
}
impl Lease {
    pub(crate) fn wait_actor_panic(&self) -> crate::Result<()> {
        while !self.probe.actor_panicked.load(Ordering::Acquire) {
            self.context
                .as_ref()
                .unwrap()
                .units()
                .check(&self.context.as_ref().unwrap().units().t)?;
            thread::yield_now();
        }
        Ok(())
    }
    pub(crate) fn raw_denials(&self) -> crate::Result<()> {
        t::raw_denials(
            self.selection.as_ref().unwrap(),
            self.context.as_ref().unwrap(),
        )
    }
    fn configure(&mut self, fault: Fault) -> crate::Result<()> {
        let context = Rc::get_mut(self.context.as_mut().unwrap())
            .ok_or(crate::Error("linked_read_early_alias"))?;
        if fault == Fault::WrongOrigin {
            let c = &context.capsule;
            let guard = c.units.t.guard(&c.root)?;
            let foreign = ArtifactBudget::provision_inventory(&guard, c.view.inventory(&guard)?)?;
            context.foreign_origin = Some(foreign.read_origin()?);
        }
        if fault == Fault::WrongUnit {
            let c = &mut context.capsule;
            let t = Arc::new(crate::team_controller::ControlUnit::new(
                c.units.t.deadline(),
                c.units.t.stop().clone(),
            )?);
            t.bind_controlled_native_budget(c.units.k.clone())?;
            c.units = Arc::new(t::Units {
                t,
                k: c.units.k.clone(),
            });
        }
        Ok(())
    }
    pub(crate) fn substitute_target(&mut self, other: &Lease) -> crate::Result<()> {
        let key = other
            .context
            .as_ref()
            .ok_or(crate::Error("linked_read_other_retired"))?
            .capsule
            .target
            .clone();
        Rc::get_mut(self.context.as_mut().unwrap())
            .ok_or(crate::Error("linked_read_early_alias"))?
            .capsule
            .target = key;
        Ok(())
    }
    fn retire(&mut self, close: Option<t::Close>) {
        drop(self.context.take());
        drop(self.selection.take());
        self.probe.retired.store(true, Ordering::Release);
        if let Some(tx) = self.sender.take() {
            let _ = tx.try_send(Retirement {
                key: self.key.clone(),
                close,
            });
        }
    }
    pub(crate) fn run(mut self, fault: Fault) -> serde_json::Value {
        let context = self.context.as_ref().unwrap().clone();
        let units = context.units().clone();
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            t::load(self.selection.take().unwrap(), context.clone(), fault)
        }));
        let (result, mut close, error) = match outcome {
            Ok(Ok((r, c))) => (Some(r), Some(c), None),
            Ok(Err(e)) => (None, None, Some(e.code())),
            Err(_) => (None, None, Some("linked_read_parent_panicked")),
        };
        if fault == Fault::DropCompletion && close.take().is_some() {
            self.probe.fault_hit.store(true, Ordering::Release);
        }
        if fault == Fault::LateCompletion && close.is_some() {
            self.probe.fault_hit.store(true, Ordering::Release);
            while std::time::Instant::now() < units.t.deadline() {
                thread::sleep(
                    units
                        .t
                        .deadline()
                        .saturating_duration_since(std::time::Instant::now()),
                );
            }
        }
        drop(context);
        self.retire(close);
        let joined = self.actor.take().unwrap().join();
        self.probe.joined.store(true, Ordering::Release);
        let qualified = joined.is_ok_and(|r| r.is_ok())
            && self.probe.consumed.load(Ordering::Acquire)
            && units.check(&units.t).is_ok();
        serde_json::json!({"qualified":qualified,"result":result,"error":error,"setup":self.setup,"calls":self.probe.callback.load(Ordering::Acquire),"loads":self.probe.loads.load(Ordering::Acquire)})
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
pub(crate) fn spawn<F: Factory>(
    factory: F,
    cached: bool,
    setup_fault: t::SetupFault,
    fault: Fault,
    panic_actor: bool,
    probe: Arc<Probe>,
    setup_probe: Arc<t::SetupProbe>,
) -> crate::Result<Lease> {
    let (tx, rx) = mpsc::sync_channel(1);
    let (retire_tx, retire_rx) = mpsc::sync_channel::<Retirement>(1);
    let p = probe.clone();
    let actor = thread::spawn(move || -> crate::Result<()> {
        let _timing = ControlledUnitTiming::start("linked_history", "setup+read");
        let setup = t::SetupUnits::new()?;
        let state = factory.construct(&setup)?;
        let State {
            writes,
            root,
            inventory,
            owner,
            engine,
            budget,
            registry,
            selection,
            scope,
            plans,
            request,
            mut port,
            stores,
        } = state;
        let prepared = t::setup(
            setup,
            &engine,
            &scope,
            plans,
            &inventory,
            request,
            port.as_mut(),
            &registry,
            &root,
            cached,
            setup_fault,
            &setup_probe,
        )?;
        drop(port);
        let engine = Rc::try_unwrap(engine)
            .map_err(|_| crate::Error("linked_read_engine_alias"))?
            .into_inner();
        let caller = engine.caller();
        let units = prepared.units;
        let guard = units.k.guard(&root)?;
        let store_refs = stores
            .iter()
            .map(|s| {
                s.try_borrow()
                    .map_err(|_| crate::Error("linked_read_store_busy"))
            })
            .collect::<crate::Result<Vec<_>>>()?;
        require(
            budget.read_origin()?.matches(&caller.budget.read_origin()?),
            "linked_read_origin",
        )?;
        let frozen = budget.freeze_read(&guard)?;
        let catalog = PinnedFile::capture_limited(
            owner.join("catalog.json"),
            None,
            super::local_checkpoint::OWNER_RECORD_LIMIT,
        )?;
        let evidence = PinnedFile::capture_limited(
            owner.join("evidence.json"),
            None,
            super::local_checkpoint::OWNER_RECORD_LIMIT,
        )?;
        let selected = ReplaceSelection::capture_pinned(
            &root,
            &owner,
            catalog.json()?,
            evidence.json()?,
            [catalog, evidence],
        )?;
        require(selected.capture_cost().0 == 14, "linked_read_k_roster")?;
        let ledger = WorkspaceBindingCapture::capture(&root, &caller.workspace)?;
        let t = ReadSet::capture(&prepared.selection)?;
        let target = prepared.selection.key();
        let phase = Arc::new(Phase {
            key: Arc::new(PhaseKey { _private: () }),
            live: AtomicBool::new(true),
            consumed: AtomicBool::new(false),
            units: units.clone(),
            target: target.clone(),
        });
        // Build a temporary local source with original FDs and actual frozen view.
        let final_domain = caller.domain.admit()?;
        let mut capsule = Capsule {
            writes_before: writes.load(Ordering::Acquire),
            writes,
            root: root.clone(),
            identity: caller.root_identity.clone(),
            workspace: caller.workspace.clone(),
            authority: caller.authority.clone(),
            batches: caller.batches.clone(),
            directory: caller
                .journal_directory
                .as_ref()
                .ok_or(crate::Error("linked_read_directory"))?
                .clone(),
            domain: final_domain.clone(),
            registry: registry.revocation(),
            scope: scope.clone(),
            first: None,
            inventory: selected,
            ledger,
            t,
            view: frozen.read_view(),
            origin: budget.read_origin()?,
            phase: phase.clone(),
            units: units.clone(),
            target: target.clone(),
            selector: selection.selected_path().into(),
            owner,
            t_inventory_path: prepared.selection.inventory().into(),
        };
        // No preload: canonical proof and FIRST observation come from ONE load.
        let local = Context {
            capsule,
            binding: RefCell::new(None),
            probe: p.clone(),
            fault: Fault::None,
            foreign_origin: None,
        };
        let (proof, first) =
            linked_historical_observed_guarded(&local, scope, 10, &units.k, &guard)
                .map_err(|_| crate::Error("linked_read_initial_history"))?;
        require(
            proof.revision() == 12 && proof.selection_records()?.is_some_and(|(_, _, r)| r == 2),
            "linked_read_initial_revision",
        )?;
        drop(proof);
        capsule = local.capsule;
        capsule.first = Some(first);
        let cost = serde_json::json!({"k_files":14,"k_bytes":capsule.inventory.capture_cost().1,"ledger_files":capsule.ledger.cost().0,"t_files":11,"t_bytes":capsule.t.bytes()});
        let setup_audit = serde_json::json!({"actual":prepared.audit,"resources":cost,"k_frames":12,"siblings":"absent"});
        drop(guard);
        p.frozen
            .store(budget.probe_mutable_borrow().is_err(), Ordering::Release);
        tx.try_send((capsule, prepared.selection, setup_audit))
            .map_err(|_| crate::Error("linked_read_receiver_closed"))?;
        p.grant.store(true, Ordering::Release);
        let panic = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            if panic_actor {
                panic!("controlled linked actor unwind");
            }
        }));
        if panic.is_err() {
            phase.live.store(false, Ordering::Release);
            p.actor_panicked.store(true, Ordering::Release);
        }
        let retirement = loop {
            if units.check(&units.t).is_err() {
                phase.live.store(false, Ordering::Release);
            }
            match retire_rx.recv_timeout(Duration::from_millis(10)) {
                Ok(r) => break r,
                Err(mpsc::RecvTimeoutError::Timeout) => (),
                Err(_) => return Err(crate::Error("linked_read_retirement_missing")),
            }
        };
        require(
            Arc::ptr_eq(&phase.key, &retirement.key),
            "linked_read_completion_key",
        )?;
        let consume = |close: &t::Close| -> crate::Result<()> {
            require(
                close.matches(&target, &phase.key),
                "linked_read_completion_target",
            )?;
            require(
                !phase.consumed.load(Ordering::Acquire),
                "linked_read_completion_reused",
            )?;
            units.check(&units.t)?;
            require(
                phase.live.load(Ordering::Acquire) && registry.revocation().live(),
                "linked_read_completion_retired",
            )?;
            final_domain.check()?;
            frozen.read_view().require_origin(&budget.read_origin()?)?;
            require(
                phase
                    .consumed
                    .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                    .is_ok(),
                "linked_read_completion_reused",
            )
        };
        let qualified = retirement
            .close
            .as_ref()
            .is_some_and(|c| consume(c).is_ok());
        if qualified {
            p.replay_rejected.store(
                retirement.close.as_ref().is_some_and(|c| {
                    consume(c)
                        .err()
                        .is_some_and(|e| e.code() == "linked_read_completion_reused")
                }),
                Ordering::Release,
            );
        }
        p.consumed.store(qualified, Ordering::Release);
        phase.live.store(false, Ordering::Release);
        p.early_release
            .store(!p.retired.load(Ordering::Acquire), Ordering::Release);
        drop(frozen);
        drop(store_refs);
        require(
            budget.probe_mutable_borrow().is_ok(),
            "linked_read_freeze_leak",
        )?;
        p.released.store(true, Ordering::Release);
        drop(selection);
        Ok(())
    });
    match rx.recv() {
        Ok((capsule, selection, setup)) => {
            let key = capsule.phase.key.clone();
            let context = Rc::new(Context {
                capsule,
                binding: RefCell::new(None),
                probe: probe.clone(),
                fault,
                foreign_origin: None,
            });
            let mut lease = Lease {
                context: Some(context),
                selection: Some(selection),
                sender: Some(retire_tx),
                actor: Some(actor),
                probe,
                key,
                setup,
            };
            lease.configure(fault)?;
            Ok(lease)
        }
        Err(_) => {
            drop(retire_tx);
            let result = actor
                .join()
                .map_err(|_| crate::Error("linked_read_setup_panicked"))?;
            Err(result
                .err()
                .unwrap_or(crate::Error("linked_read_missing_grant")))
        }
    }
}
