//! Actual four-role selected Host queue integration. No fake Recorded receipts.
use super::*;
use crate::storage::WorkspaceGuard;
struct Metadata {
    _fixture: Option<Flow>,
    original: Selected,
    _issuer_engine: NativeCoordination,
    disk: DiskInventory,
    closed: Rc<Cell<bool>>,
    linked_probe: Option<Rc<LinkedProbe>>,
    inventory: Rc<InventoryCustody>,
}
thread_local! {
    static RESTORED_CALLERS: Cell<usize> = const { Cell::new(0) };
    static RESTORE_HOST_CALLBACKS: Cell<usize> = const { Cell::new(0) };
}
struct RestoreObservedHost(Host);
impl CoordinationHost for RestoreObservedHost {
    fn controller_selection_snapshot(
        &self,
        b: crate::coordination::native::SelectionBinding<'_>,
    ) -> crate::Result<crate::coordination::native::ControllerSelectionSnapshot> {
        RESTORE_HOST_CALLBACKS.with(|n| n.set(n.get() + 1));
        self.0.controller_selection_snapshot(b)
    }
    fn receipt_response_bound(
        &self,
        p: &NativeProfile,
        r: &Value,
    ) -> crate::Result<crate::coordination::native::trust::ReceiptResponseBound> {
        RESTORE_HOST_CALLBACKS.with(|n| n.set(n.get() + 1));
        self.0.receipt_response_bound(p, r)
    }
    fn settlement_read_authority(&self) -> crate::Result<Rc<Cell<bool>>> {
        RESTORE_HOST_CALLBACKS.with(|n| n.set(n.get() + 1));
        self.0.settlement_read_authority()
    }
    fn authorize_control(&self, r: &Request, c: &Control) -> crate::Result<()> {
        RESTORE_HOST_CALLBACKS.with(|n| n.set(n.get() + 1));
        self.0.authorize_control(r, c)
    }
    fn authorize_read(&self, a: &str) -> crate::Result<()> {
        RESTORE_HOST_CALLBACKS.with(|n| n.set(n.get() + 1));
        self.0.authorize_read(a)
    }
    fn profile(&self, r: &ExactRef) -> crate::Result<&NativeProfile> {
        RESTORE_HOST_CALLBACKS.with(|n| n.set(n.get() + 1));
        self.0.profile(r)
    }
    fn sources(&self, c: &Caller, r: u64, n: u64) -> crate::Result<SelectedSources<'_>> {
        RESTORE_HOST_CALLBACKS.with(|count| count.set(count.get() + 1));
        self.0.sources(c, r, n)
    }
}
struct InventoryCustody {
    path: PathBuf,
    directory: RefCell<Option<tempfile::TempDir>>,
}
impl InventoryCustody {
    fn new(root: &Path) -> Rc<Self> {
        let qa = t::controlled_dispatcher_qa_root().unwrap();
        assert_eq!(root.parent(), Some(qa.as_path()));
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let identity = fs::symlink_metadata(root).unwrap();
        let prefix = format!(
            "{}-t-inventory-{}-{}-",
            root.file_name().unwrap().to_str().unwrap(),
            identity.dev(),
            identity.ino()
        );
        let directory = tempfile::Builder::new()
            .prefix(&prefix)
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir_in(&qa)
            .expect("QA inventory creation with explicit Unix mode 0700 must succeed");
        let actual = fs::symlink_metadata(directory.path()).unwrap();
        assert!(
            actual.is_dir() && !actual.file_type().is_symlink() && actual.mode() & 0o7777 == 0o700,
            "QA inventory creation postcheck: directory={} no_symlink={} mode={:04o}; exact 0700 required before adoption",
            actual.is_dir(),
            !actual.file_type().is_symlink(),
            actual.mode() & 0o7777
        );
        Rc::new(Self {
            path: directory.path().into(),
            directory: RefCell::new(Some(directory)),
        })
    }
    fn retain(&self) {
        if let Some(directory) = self.directory.borrow_mut().take() {
            let _ = directory.keep();
        }
    }
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum LinkedFault {
    None,
    KAndOldT,
    OldT,
    ExternalTInventory,
}
struct LinkedProbe {
    fault: LinkedFault,
    armed: Cell<bool>,
    before: Cell<usize>,
    after: Cell<usize>,
    mutated: Cell<bool>,
    validated_k_tip: RefCell<Option<ExactRef>>,
    final_linked_k_tip: RefCell<Option<ExactRef>>,
    mutations: RefCell<Vec<Value>>,
}
impl LinkedProbe {
    fn new(fault: LinkedFault) -> Rc<Self> {
        Rc::new(Self {
            fault,
            armed: Cell::new(false),
            before: Cell::new(0),
            after: Cell::new(0),
            mutated: Cell::new(false),
            validated_k_tip: RefCell::new(None),
            final_linked_k_tip: RefCell::new(None),
            mutations: RefCell::new(Vec::new()),
        })
    }
}
struct ArmLinkedInventory {
    base: DiskInventory,
    probe: Rc<LinkedProbe>,
}
impl InventoryHost for ArmLinkedInventory {
    fn validate(
        &self,
        required: &InventoryRequirement<'_>,
        actual: BudgetInventory,
    ) -> crate::Result<Vec<u64>> {
        self.base.validate(required, actual)
    }
    fn validate_settlement(
        &self,
        required: &InventoryRequirement<'_>,
        actual: BudgetInventory,
    ) -> crate::Result<Vec<u64>> {
        let unsettled = self.base.validate_settlement(required, actual)?;
        if unsettled.is_empty() {
            *self.probe.validated_k_tip.borrow_mut() = required.history_tip.cloned();
            self.probe.armed.set(true);
        }
        Ok(unsettled)
    }
}
struct FinalLinkedHistory {
    base: Rc<dyn t::LinkedHistorySource>,
    root: PathBuf,
    probe: Rc<LinkedProbe>,
    inventory: PathBuf,
}
impl t::LinkedHistorySource for FinalLinkedHistory {
    fn history(
        &self,
        edge: &t::SelectedPlanLineage,
        guard: &WorkspaceGuard,
        unit: &t::ControlUnit,
    ) -> crate::Result<crate::coordination::native::LinkedSelectionProof> {
        self.base.history(edge, guard, unit)
    }
    fn history_settlement(
        &self,
        edge: &t::SelectedPlanLineage,
        guard: &WorkspaceGuard,
        unit: &t::ControlUnit,
    ) -> crate::Result<crate::coordination::native::LinkedSelectionProof> {
        let proof = self.base.history_settlement(edge, guard, unit)?;
        unit.check()?;
        if !self.probe.armed.get() {
            self.probe.before.set(self.probe.before.get() + 1);
            return Ok(proof);
        }
        self.probe.after.set(self.probe.after.get() + 1);
        *self.probe.final_linked_k_tip.borrow_mut() = proof.controlled_tip().clone();
        if self.probe.fault == LinkedFault::None || self.probe.mutated.replace(true) {
            return Ok(proof);
        }
        let paths = match self.probe.fault {
            LinkedFault::KAndOldT => vec![
                self.root.join("state/coordination-native-v1/000001.json"),
                self.root.join("state/team-controller-v1/000001.json"),
            ],
            LinkedFault::OldT => vec![self.root.join("state/team-controller-v1/000001.json")],
            LinkedFault::ExternalTInventory => {
                vec![self.inventory.join("ownership.log")]
            }
            LinkedFault::None => unreachable!(),
        };
        for path in paths {
            unit.check()?;
            let before = crate::native_delivery::raw_sha256(&fs::read(&path)?);
            use std::{
                io::{Read, Seek},
                os::unix::fs::OpenOptionsExt,
            };
            let mut file = fs::OpenOptions::new()
                .read(true)
                .write(true)
                .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
                .open(&path)?;
            use std::os::unix::fs::MetadataExt;
            let opened = file.metadata()?;
            let mut byte = [0];
            file.read_exact(&mut byte)?;
            file.rewind()?;
            byte[0] ^= 1;
            file.write_all(&byte)?;
            let after = crate::native_delivery::raw_sha256(&fs::read(&path)?);
            self.probe.mutations.borrow_mut().push(json!({
                "leaf":path.strip_prefix(&self.root).unwrap_or(&path),
                "opened_identity":{"device":opened.dev().to_string(),"inode":opened.ino().to_string()},
                "before_sha256":before,"after_sha256":after
            }));
            unit.check()?;
        }
        Ok(proof)
    }
}
fn retain_unknown(fixture: Flow, inventory: &InventoryCustody) {
    let qa = t::controlled_dispatcher_qa_root()
        .expect("QA-owned disk-backed TMPDIR required for retention");
    let Flow { d, .. } = fixture;
    let DurableFixture { f, .. } = d;
    let Fixture { dir, .. } = f;
    let root = dir.keep();
    inventory.retain();
    assert!(
        root.starts_with(&qa)
            && inventory.path.parent() == Some(qa.as_path())
            && !inventory.path.starts_with(&root),
        "retained fixture escaped QA-owned TMPDIR"
    );
    let report = qa.join("dispatcher-retained.jsonl");
    let written = (|| -> crate::Result<()> {
        let unit = t::ControlUnit::metadata()?;
        let mut file = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(&report)?;
        while !crate::platform::try_workspace_lock(&file)? {
            unit.pause()?;
        }
        let metadata = unit.checked(|| file.metadata())?;
        use std::os::unix::fs::MetadataExt;
        require(
            metadata.nlink() == 1
                && metadata.uid() == unsafe { libc::geteuid() }
                && metadata.mode() & 0o7777 == 0o600,
            "dispatcher_qa_retention_privacy",
        )?;
        let mut record = encode(
            &json!({"root":root,"inventory":inventory.path,"reason":"original resource custody unknown","cleanup":"outer QA owner must stop and reap original descendants before exact workspace and inventory root removal"}),
        )?;
        record.push(b'\n');
        require(
            metadata.len() + record.len() as u64 <= 64 * 1024,
            "dispatcher_qa_retention_limit",
        )?;
        unit.checked(|| file.write_all(&record))?;
        unit.checked(|| file.sync_all())?;
        Ok(())
    })();
    eprintln!(
        "retained bounded dispatcher workspace {} and inventory {} after owner loss/unknown closure; original native/resource custody must be confirmed before exact cleanup",
        root.display(),
        inventory.path.display()
    );
    assert!(
        written.is_ok(),
        "outer cleanup report {} failed: {:?}; retained root {}",
        report.display(),
        written.err(),
        root.display()
    );
}
struct ScopedFixture {
    fixture: Option<Flow>,
    cleanup_confirmed: bool,
    closed: Rc<Cell<bool>>,
    inventory: Rc<InventoryCustody>,
}
impl std::ops::Deref for ScopedFixture {
    type Target = Flow;
    fn deref(&self) -> &Flow {
        self.fixture.as_ref().unwrap()
    }
}
impl ScopedFixture {
    fn allow_cleanup(&mut self) {
        self.cleanup_confirmed = true;
    }
}
impl Drop for ScopedFixture {
    fn drop(&mut self) {
        if !self.cleanup_confirmed && !self.closed.get() {
            if let Some(fixture) = self.fixture.take() {
                retain_unknown(fixture, &self.inventory);
            }
        }
    }
}
impl t::SettlementSource for Metadata {
    fn resources_closed(&mut self, _proof: &t::ClosedOwnedScope) {
        self.closed.set(true);
    }
    fn owner_lost(&mut self) {
        if !self.closed.get()
            && let Some(fixture) = self._fixture.take()
        {
            retain_unknown(fixture, &self.inventory);
        }
    }
    fn restore(
        &self,
        guard: &WorkspaceGuard,
        unit: &t::ControlUnit,
    ) -> crate::Result<NativeCoordination> {
        unit.check()?;
        let catalog = self.disk.catalog()?;
        let evidence = self.disk.evidence()?;
        let budget = ArtifactBudget::provision_inventory(guard, read_counts(&evidence["budget"]))?;
        let caller = TrustedCoordinationCaller::provision(
            guard,
            self.original.selected_domain.fork()?,
            "authority".into(),
            serde_json::from_value(catalog["workspace"].clone())?,
            selected_batches(&catalog),
            Box::new(RestoreObservedHost(Host {
                profiles: vec![],
                sources: vec![],
                authorized: Rc::new(Cell::new(true)),
                twin: None,
                choice: Rc::new(ProfileChoice::default()),
            })),
            match &self.linked_probe {
                Some(probe) => Box::new(ArmLinkedInventory {
                    base: self.disk.clone(),
                    probe: probe.clone(),
                }),
                None => Box::new(self.disk.clone()) as Box<dyn InventoryHost>,
            },
            budget,
        )?;
        RESTORED_CALLERS.with(|n| n.set(n.get() + 1));
        unit.check()?;
        Ok(NativeCoordination::provision(caller))
    }
}

#[test]
fn matrix_actual_settlement_source_restore_full_claim_positive_then_domain_retirement_denies() {
    let mut fixture = Flow::from_durable(DurableFixture::from_fixture(
        Fixture::with_selected_domain(None, true),
        false,
        None,
    ));
    fixture.prior_verifier_no_execution();
    let root = fixture.d.f.dir.path().to_owned();
    write_owned(
        &root.join("normal-builds.json"),
        &json!({"a":rf("djinn"),"b":rf("djinn"),"c":rf("djinn"),"d":rf("djinn")}),
    );
    write_owned(
        &root.join("normal-operator.json"),
        &json!({"commands":[],"fault":0}),
    );
    approvals::Record::enroll(&root, &fixture.d.disk.catalog().unwrap()).unwrap();
    let (original, issuer) = Selected::restore_deferred(
        &root,
        fixture.d.f.selected_domain.member().unwrap(),
        None,
        true,
    )
    .unwrap();
    let history = store::load(fixture.d.f.engine.caller()).unwrap();
    let slot = history
        .state
        .slots
        .values()
        .find(|slot| slot.declaration.caller.attempt_id == "d-0")
        .unwrap();
    assert!(slot.proven_no_execution());
    assert_eq!(slot.effects.len(), 1);
    let effect = &slot.effects[0];
    let callers = [slot.declaration.caller.clone()];
    let claims = [crate::coordination::native::SettlementClaim {
        caller: callers[0].clone(),
        operation: effect.operation,
        assignment_revision: effect.assignment_revision,
        key: effect.request_ref.id.clone(),
        digest: effect.request_sha256.clone(),
        prepared: history.entries["prepare-prior-d"]
            .stage
            .receipt
            .as_ref()
            .unwrap()
            .record_ref
            .clone()
            .unwrap(),
        receipt: Some(
            serde_json::from_value(
                crate::coordination::wire::receipt_ref(&slot.facts.receipts[0]).unwrap(),
            )
            .unwrap(),
        ),
    }];
    let inventory = tempfile::tempdir().unwrap();
    let metadata = Metadata {
        _fixture: None,
        original,
        _issuer_engine: issuer,
        disk: fixture.d.disk.clone(),
        closed: Rc::new(Cell::new(false)),
        linked_probe: None,
        inventory: Rc::new(InventoryCustody {
            path: inventory.path().to_owned(),
            directory: RefCell::new(Some(inventory)),
        }),
    };
    let unit = t::ControlUnit::metadata().unwrap();
    let guard = unit.guard(&root).unwrap();
    RESTORED_CALLERS.with(|n| n.set(0));
    RESTORE_HOST_CALLBACKS.with(|n| n.set(0));
    // Invoke the ACTUAL trait implementation, not a parallel constructor helper.
    let restored = t::SettlementSource::restore(&metadata, &guard, &unit).unwrap();
    assert_eq!(RESTORED_CALLERS.with(Cell::get), 1);
    let budget = EffectBudget::new(unit.deadline(), unit.stop().flag()).unwrap();
    let proof = restored
        .closed_scope_settlement(&callers, &claims, &guard, &budget)
        .unwrap();
    restored
        .validate_closed_scope_settlement(&proof, &guard, &budget)
        .unwrap();
    assert!(RESTORE_HOST_CALLBACKS.with(Cell::get) > 0);
    proof.check_domain().unwrap();
    unit.check().unwrap();
    fixture.d.f.selected_domain.select_intent().unwrap();
    RESTORED_CALLERS.with(|n| n.set(0));
    RESTORE_HOST_CALLBACKS.with(|n| n.set(0));
    let before = snapshot(&root);
    let usage = fixture.d.f.budget.inventory(&guard).unwrap();
    assert_eq!(
        t::SettlementSource::restore(&metadata, &guard, &unit)
            .err()
            .unwrap()
            .code(),
        "scope_guard_retired"
    );
    assert_eq!(
        proof.check_domain().unwrap_err().code(),
        "scope_guard_retired"
    );
    assert_eq!(
        restored
            .validate_closed_scope_settlement(&proof, &guard, &budget)
            .unwrap_err()
            .reason,
        Reason::Unauthorized
    );
    unit.check().unwrap();
    assert_eq!(RESTORED_CALLERS.with(Cell::get), 0);
    assert_eq!(RESTORE_HOST_CALLBACKS.with(Cell::get), 0);
    assert_eq!(fixture.d.f.budget.inventory(&guard).unwrap(), usage);
    assert_eq!(snapshot(&root), before);
}
/// Assertion data only: no execution selection, profiles, consent, approvals,
/// native evidence import/invocation, resource token or settlement proof.
fn inspect_native_history(
    root: &Path,
    domain: &crate::coordination::native::authority_domain::DomainCapability,
) -> crate::Result<store::History> {
    let unit = t::ControlUnit::metadata()?;
    let guard = unit.guard(root)?;
    let capture =
        crate::read_fs::observed::Capture::begin_settlement(unit.deadline(), unit.stop().flag())?;
    guard.observe_lock()?;
    let disk = DiskInventory::restore(root, &root.join("owned-inventory-evidence"))?;
    let catalog = disk.catalog()?;
    let evidence = disk.evidence()?;
    let accounting = ArtifactBudget::provision_inventory(&guard, read_counts(&evidence["budget"]))?;
    let workspace = serde_json::from_value(catalog["workspace"].clone())?;
    let authority = catalog["authority_id"]
        .as_str()
        .ok_or(crate::Error("dispatcher_inspection_authority"))?
        .to_owned();
    let caller = TrustedCoordinationCaller::provision(
        &guard,
        domain.fork()?,
        authority.clone(),
        workspace,
        selected_batches(&catalog),
        Box::new(Host {
            profiles: vec![],
            sources: vec![],
            authorized: Rc::new(Cell::new(true)),
            twin: None,
            choice: Rc::new(ProfileChoice::default()),
        }),
        Box::new(disk),
        accounting,
    )?;
    caller.controller_queue_scope(&guard, &caller.workspace, &authority)?;
    let budget = EffectBudget::new(unit.deadline(), unit.stop().flag())?;
    let (history, observation) = store::load_observed(&caller, &budget)
        .map_err(|_| crate::Error("dispatcher_inspection_history"))?;
    // Running/pending histories can have a genuinely validated nonempty
    // unsettled list. Inspection never treats this as settlement completion.
    let _ = store::inventory(&caller, &guard, &history)
        .map_err(|_| crate::Error("dispatcher_inspection_inventory"))?;
    require(
        store::reread_matches(&caller, &observation, &budget)
            .map_err(|_| crate::Error("dispatcher_inspection_reread"))?,
        "dispatcher_inspection_history_changed",
    )?;
    let reads = capture.finish()?;
    reads.check()?;
    unit.check()?;
    Ok(history)
}

#[test]
fn dispatcher_readonly_history_observer_uses_current_catalog_pins_and_rejects_bad_accounting() {
    let (team, fixture) = prepared_scoped(true);
    let mut fixture = fixture.unwrap();
    let root = team.workspace_root().to_path_buf();
    // WRITER setup uses the ordinary trusted profile/source selection. The
    // observer below remains a separate empty-profile/source READ-ONLY caller.
    // No Run, Owner, reservation, admission or native invocation is performed.
    let (mut writer, mut engine) =
        Selected::restore(&root, fixture.d.f.selected_domain.member().unwrap(), None).unwrap();
    let pin = selected_batches(&fixture.d.disk.catalog().unwrap())[0].pins[0].clone();
    assert_eq!(writer.batch.pins[0].profile_ref, pin.profile_ref);
    assert!(engine.caller().host.profile(&pin.profile_ref).is_ok());
    assert!(
        engine
            .caller()
            .host
            .sources(&pin.role.caller, 1, 10)
            .is_ok()
    );
    let bind_unit = t::ControlUnit::metadata().unwrap();
    let bind_budget = EffectBudget::new(bind_unit.deadline(), bind_unit.stop().flag()).unwrap();
    let bind = t::NormalInputs::control(
        &mut writer,
        t::RunControl::Bind,
        &mut engine,
        0,
        10,
        &bind_unit,
    )
    .unwrap();
    let bind_result = t::CoordinationPort::apply(
        &mut ControllerJournal(&fixture.d.disk),
        &mut engine,
        &encode(&bind).unwrap(),
        &bind_budget,
    )
    .unwrap();
    assert_eq!(bind_result.receipt.outcome, Outcome::Recorded);
    assert_eq!(bind_result.durability, Durability::Committed);
    bind_unit.check().unwrap();
    // Bind has finished. Declare is a distinct metadata call with its own
    // original bounded unit, not a renewal of an in-flight operation.
    let declare_unit = t::ControlUnit::metadata().unwrap();
    let declare_budget =
        EffectBudget::new(declare_unit.deadline(), declare_unit.stop().flag()).unwrap();
    let declare = t::NormalInputs::control(
        &mut writer,
        t::RunControl::Declare(0),
        &mut engine,
        2,
        10,
        &declare_unit,
    )
    .unwrap();
    assert!(
        matches!(&declare.control, Control::DeclareSlot(slot) if slot.purpose == types::Purpose::Contribute && slot.selection.is_some() && slot.profile_ref == pin.profile_ref)
    );
    let declared = t::CoordinationPort::apply(
        &mut ControllerJournal(&fixture.d.disk),
        &mut engine,
        &encode(&declare).unwrap(),
        &declare_budget,
    )
    .unwrap();
    assert_eq!(declared.receipt.outcome, Outcome::Recorded);
    assert_eq!(declared.durability, Durability::Committed);
    declare_unit.check().unwrap();
    let history = inspect_native_history(&root, &fixture.d.f.engine.caller().domain).unwrap();
    assert_eq!(history.frames, 4);
    assert_eq!(
        history
            .state
            .slot(&pin.role.caller)
            .unwrap()
            .declaration
            .profile_ref,
        pin.profile_ref
    );
    for name in ["a", "b", "c", "d"] {
        for operation in ["reserve", "admit", "cancel"] {
            assert!(
                !root
                    .join(format!("normal-invoke-{name}-{operation}"))
                    .exists()
            );
        }
    }
    let mut bad = fixture.d.disk.evidence().unwrap();
    bad["budget"]["retained"] = json!(0);
    fixture.d.disk.save(&bad);
    assert!(
        inspect_native_history(&root, &fixture.d.f.engine.caller().domain).is_err(),
        "bad current accounting cannot fall back to retained caller state"
    );
    drop(engine);
    drop(team);
    fixture.allow_cleanup(); // Only metadata bind/declare, no native descendants.
}

#[test]
fn dispatcher_readonly_history_observer_keeps_valid_unsettled_history_as_data() {
    t::controlled_dispatcher_qa_root().unwrap();
    let mut fixture = DurableFixture::new(false);
    let request = fixture.f.bind("inspection-pending", 0, 10);
    let result = fixture
        .apply_with(
            &request,
            &SyncFault {
                at: 3,
                count: Cell::new(0),
            },
        )
        .unwrap();
    assert_eq!(result.durability, Durability::DurabilityUncertain);
    let history =
        inspect_native_history(fixture.f.dir.path(), &fixture.f.engine.caller().domain).unwrap();
    assert_eq!(history.frames, 1);
    assert_eq!(history.pending.as_deref(), Some("inspection-pending"));
    assert!(!history.entries["inspection-pending"].confirmed);
}
struct WithheldMetadata {
    base: Box<dyn t::SettlementSource>,
    available: Rc<Cell<bool>>,
}
impl t::SettlementSource for WithheldMetadata {
    fn resources_closed(&mut self, proof: &t::ClosedOwnedScope) {
        self.base.resources_closed(proof);
    }
    fn owner_lost(&mut self) {
        self.base.owner_lost();
    }
    fn restore(
        &self,
        guard: &WorkspaceGuard,
        unit: &t::ControlUnit,
    ) -> crate::Result<NativeCoordination> {
        require(
            self.available.get(),
            "controlled_independent_metadata_unavailable",
        )?;
        self.base.restore(guard, unit)
    }
}
fn import_new_qualified_terminal_observation(
    root: &Path,
    domain: &crate::coordination::native::authority_domain::DomainCapability,
) {
    let unit = t::ControlUnit::metadata().unwrap();
    let budget = EffectBudget::new(unit.deadline(), unit.stop().flag()).unwrap();
    // Read-only restore: no execution install, semantic grants, consent refresh
    // or invocation permits. Only physically available original receipt bindings.
    let (selected, engine) =
        Selected::restore(root, domain.fork().unwrap(), Some(&budget)).unwrap();
    let mut caller = engine.into_caller();
    let history = store::load(&caller).unwrap();
    let slot = history.state.slot(&who("a")).unwrap();
    assert!(slot.terminal());
    let runtime = read_owned(&root.join("runtime-a.json")).unwrap();
    let reads = Rc::new(ReadProfiles::new());
    let profile = try_runtime_profile_with_attempt(
        root,
        caller.workspace.clone(),
        "a",
        controlled_producer(),
        Some(selected.builds["a"].clone()),
        |inner| {
            let (reader, clock) = t::controlled_reader(inner);
            clock.controlled_enroll_with_stop(unit.deadline(), unit.stop().flag());
            reader
        },
        Some(AttemptSelection {
            reserve: runtime["reserve_request"].clone(),
            admit: Some(runtime["admit_request"].clone()),
            cancellations: vec![],
            source_manifest_ref: serde_json::from_value(runtime["source_manifest_ref"].clone())
                .unwrap(),
        }),
    )
    .unwrap();
    reads.profiles[0]
        .set((
            profile,
            serde_json::from_value(runtime["source_manifest_ref"].clone()).unwrap(),
        ))
        .ok()
        .unwrap();
    caller
        .host
        .map_inner(|base| Box::new(ReadHost { base, reads }));
    let mut engine = NativeCoordination::provision(caller);
    let header = ImportHeader {
        contract: CONTRACT.into(),
        authority_id: "authority".into(),
        request_id: "dispatcher-new-qualified-terminal-observation".into(),
        expected_revision: history.frames as u64,
        at_unix_ms: history.time + 1,
        caller: who("a"),
        assignment_revision: slot.revision,
        source_manifest_ref: serde_json::from_value(runtime["source_manifest_ref"].clone())
            .unwrap(),
        profile_ref: selected.batch.pins[0].profile_ref.clone(),
    };
    let selector = ProofSelector::decode(&encode(&json!({"kind":"observation","selector":{"contract":codec::CONTRACT,"caller":who("a"),"reservation_ref":runtime["observation"]["reservation_ref"]}})).unwrap()).unwrap();
    let proof = engine
        .controller_verify_native(&header, selector, &budget)
        .unwrap();
    assert_eq!(proof.record()["observation"]["state"], "result_available");
    assert_eq!(
        proof.record()["observation"]["local_termination"],
        "observed"
    );
    let report = t::CoordinationPort::import(
        &mut ControllerJournal(&selected.disk),
        &mut engine,
        header,
        &proof,
        &budget,
    )
    .unwrap();
    assert_eq!(report.receipt.outcome, Outcome::Recorded);
    assert_eq!(report.durability, Durability::Committed);
    budget.check().unwrap();
}
fn prepared_scoped(retain_fixture: bool) -> (t::PreparedTeam, Option<ScopedFixture>) {
    prepared_case(retain_fixture, 0)
}
fn prepared_case(retain_fixture: bool, fault: u64) -> (t::PreparedTeam, Option<ScopedFixture>) {
    let (team, fixture, _) = prepared_selected(retain_fixture, fault, None);
    (team, fixture)
}
fn prepared_selected(
    retain_fixture: bool,
    fault: u64,
    linked_probe: Option<Rc<LinkedProbe>>,
) -> (
    t::PreparedTeam,
    Option<ScopedFixture>,
    Option<t::NormalSelection>,
) {
    t::controlled_dispatcher_qa_root().unwrap();
    let (fixture, root, plan) = prepare_normal_case(true, fault);
    let inventory = InventoryCustody::new(&root);
    assert_eq!(
        fixture.revision(),
        0,
        "queued intent preparation must not Bind/Reserve/Admit/Run"
    );
    let linked = if fault == 20 {
        let mut selection = prepare_normal_rework(&fixture, &root, &plan);
        if let Some(probe) = &linked_probe {
            selection.history = Rc::new(FinalLinkedHistory {
                base: selection.history.clone(),
                root: root.clone(),
                probe: probe.clone(),
                inventory: inventory.path.clone(),
            });
        }
        Some(selection)
    } else {
        approvals::Record::enroll(&root, &fixture.d.disk.catalog().unwrap()).unwrap();
        None
    };
    let budget = EffectBudget::new(
        Instant::now() + Duration::from_secs(3),
        Arc::new(AtomicBool::new(false)),
    )
    .unwrap();
    let cap = fixture
        .d
        .f
        .engine
        .enroll_journal_directory(&budget)
        .unwrap();
    let selection = t::prepare_dispatcher_selection_with_linked(
        &root,
        &inventory.path,
        plan,
        cap,
        true,
        linked.as_ref(),
        fixture.d.f.selected_domain.member().unwrap(),
    )
    .unwrap();
    let unit = t::ControlUnit::metadata().unwrap();
    let capture =
        crate::read_fs::observed::Capture::begin(unit.deadline(), unit.stop().flag()).unwrap();
    t::OriginalQueuedEnrollment::observe_original_inputs(&root, &inventory.path, &unit).unwrap();
    let (mut original, issuer_engine) =
        Selected::restore(&root, fixture.d.f.selected_domain.member().unwrap(), None).unwrap();
    let consumed = capture.finish().unwrap();
    let enrollment = t::OriginalQueuedEnrollment::controlled_capture(
        &selection,
        issuer_engine.caller(),
        10,
        240010,
        &consumed,
        original.selection_owner.as_ref().unwrap().clone(),
        &unit,
    )
    .unwrap();
    original.queue_revoker = Some(enrollment.revoker());
    let disk = fixture.d.disk.clone();
    let closed = Rc::new(Cell::new(false));
    let (owned, retained) = if retain_fixture {
        (None, Some(fixture))
    } else {
        (Some(fixture), None)
    };
    (
        t::PreparedTeam {
            selection,
            enrollment,
            metadata: Box::new(Metadata {
                _fixture: owned,
                original,
                _issuer_engine: issuer_engine,
                disk,
                closed: closed.clone(),
                linked_probe,
                inventory: inventory.clone(),
            }),
        },
        retained.map(|fixture| ScopedFixture {
            fixture: Some(fixture),
            cleanup_confirmed: false,
            closed,
            inventory,
        }),
        linked,
    )
}
fn prepared() -> t::PreparedTeam {
    prepared_scoped(false).0
}
fn assert_wait_target(
    dispatcher: &t::Dispatcher,
    slot: usize,
    state: t::TicketState,
    root: &Path,
    reached: bool,
    target: &str,
) {
    if reached
        || !matches!(
            state,
            t::TicketState::Unknown | t::TicketState::Cancelled | t::TicketState::Finished
        )
    {
        return;
    }
    let (child_success, error) = dispatcher.controlled_diagnostics(slot);
    let result_error = read_owned(&root.join("normal-result.json"))
        .ok()
        .map(|result| result["error"].clone());
    assert!(
        !matches!(
            state,
            t::TicketState::Unknown | t::TicketState::Cancelled | t::TicketState::Finished
        ),
        "target {target} was not reached: ticket={state:?} original_child_exit_success={child_success:?} dispatcher_error={error:?} normal_result_error={result_error:?}"
    );
}
fn reselect(fixture: &ScopedFixture) -> t::PreparedTeam {
    let root = fixture.d.f.dir.path();
    let plan = serde_json::from_value(read_owned(&root.join("selected-normal-plan.json")).unwrap())
        .unwrap();
    let unit = t::ControlUnit::metadata().unwrap();
    let budget = EffectBudget::new(unit.deadline(), unit.stop().flag()).unwrap();
    let cap = fixture
        .d
        .f
        .engine
        .enroll_journal_directory(&budget)
        .unwrap();
    let selection = t::prepare_dispatcher_selection(
        root,
        &fixture.inventory.path,
        plan,
        cap,
        false,
        fixture.d.f.selected_domain.member().unwrap(),
    )
    .unwrap();
    let unit = t::ControlUnit::metadata().unwrap();
    let capture =
        crate::read_fs::observed::Capture::begin(unit.deadline(), unit.stop().flag()).unwrap();
    t::OriginalQueuedEnrollment::observe_original_inputs(root, &fixture.inventory.path, &unit)
        .unwrap();
    let (mut original, issuer_engine) =
        Selected::restore(root, fixture.d.f.selected_domain.member().unwrap(), None).unwrap();
    let consumed = capture.finish().unwrap();
    let enrollment = t::OriginalQueuedEnrollment::controlled_capture(
        &selection,
        issuer_engine.caller(),
        10,
        240010,
        &consumed,
        original.selection_owner.as_ref().unwrap().clone(),
        &unit,
    )
    .unwrap();
    original.queue_revoker = Some(enrollment.revoker());
    t::PreparedTeam {
        selection,
        enrollment,
        metadata: Box::new(Metadata {
            _fixture: None,
            original,
            _issuer_engine: issuer_engine,
            disk: fixture.d.disk.clone(),
            closed: Rc::new(Cell::new(false)),
            linked_probe: None,
            inventory: fixture.inventory.clone(),
        }),
    }
}

#[test]
fn dispatcher_inventory_layout_is_private_external_owned_and_stable_on_reselect() {
    use std::os::unix::fs::MetadataExt;
    let (team, fixture) = prepared_scoped(true);
    let mut fixture = fixture.unwrap();
    let root = team.workspace_root().to_path_buf();
    let inventory = fixture.inventory.path.clone();
    let qa = t::controlled_dispatcher_qa_root().unwrap();
    assert_eq!(root.parent(), Some(qa.as_path()));
    assert_eq!(inventory.parent(), Some(qa.as_path()));
    assert!(!inventory.starts_with(&root));
    assert!(!root.join("queued-t-inventory").exists());
    let root_meta = fs::symlink_metadata(&root).unwrap();
    let inventory_meta = fs::symlink_metadata(&inventory).unwrap();
    assert!(inventory_meta.is_dir() && !inventory_meta.file_type().is_symlink());
    assert_eq!(inventory_meta.mode() & 0o7777, 0o700);
    assert_eq!(inventory_meta.uid(), unsafe { libc::geteuid() });
    let catalog = read_owned(&inventory.join("catalog")).unwrap();
    assert_eq!(catalog["root"], json!(root));
    assert_eq!(
        catalog["root_identity"],
        json!({"device":root_meta.dev().to_string(),"inode":root_meta.ino().to_string()})
    );
    assert_eq!(
        catalog["inventory_identity"],
        json!({"device":inventory_meta.dev().to_string(),"inode":inventory_meta.ino().to_string()})
    );
    assert_eq!(
        catalog["workspace"],
        json!(team.selection.plan.workspace_binding)
    );
    assert_eq!(
        catalog["authority_id"],
        json!(team.selection.plan.authority_id)
    );
    let catalog_bytes = fs::read(inventory.join("catalog")).unwrap();
    let log_bytes = fs::read(inventory.join("ownership.log")).unwrap();
    let repeated = reselect(&fixture);
    assert_eq!(fs::read(inventory.join("catalog")).unwrap(), catalog_bytes);
    assert_eq!(
        fs::read(inventory.join("ownership.log")).unwrap(),
        log_bytes
    );
    assert_eq!(fixture.revision(), 0);
    drop(repeated);

    let budget = EffectBudget::new(
        Instant::now() + Duration::from_secs(3),
        Arc::new(AtomicBool::new(false)),
    )
    .unwrap();
    let cap = fixture
        .d
        .f
        .engine
        .enroll_journal_directory(&budget)
        .unwrap();
    fs::rename(inventory.join("catalog"), inventory.join("saved-catalog")).unwrap();
    let missing = t::prepare_dispatcher_selection(
        &root,
        &inventory,
        team.selection.plan.clone(),
        cap,
        false,
        fixture.d.f.selected_domain.member().unwrap(),
    );
    assert!(
        missing.is_err(),
        "create=false cannot discover or initialize a missing inventory catalog"
    );
    assert!(!inventory.join("catalog").exists());
    assert_eq!(
        fs::read(inventory.join("ownership.log")).unwrap(),
        log_bytes
    );
    fs::rename(inventory.join("saved-catalog"), inventory.join("catalog")).unwrap();
    drop(team);
    assert!(
        inventory.exists(),
        "the fixture retains the same explicit inventory ownership"
    );
    fixture.allow_cleanup(); // No Run or native invocation occurred.
    drop(fixture);
    assert!(!root.exists());
    assert!(
        !inventory.exists(),
        "owned sibling must not leak on confirmed safe teardown"
    );
}

fn queued_linked_case(fault: LinkedFault) {
    let parent = tempfile::tempdir().unwrap();
    let domain = t::SelectedDomain::enroll(
        &parent.path().join("domain"),
        rf("explicit-linked-test-domain"),
    )
    .unwrap();
    let probe = LinkedProbe::new(fault);
    let (mut team, mut fixture, approved) = prepared_selected(true, 20, Some(probe.clone()));
    let approved = approved.unwrap();
    let root = team.workspace_root().to_path_buf();
    let available = Rc::new(Cell::new(false));
    team.metadata = Box::new(WithheldMetadata {
        base: team.metadata,
        available: available.clone(),
    });
    let two_slot = matches!(
        fault,
        LinkedFault::KAndOldT | LinkedFault::OldT | LinkedFault::ExternalTInventory
    );
    let companion_available = Rc::new(Cell::new(false));
    let mut fifo_teams = Vec::new();
    let mut fifo_fixtures = Vec::new();
    if two_slot {
        // Prepare ALL three intents before activation. Their original capture,
        // approval and source clocks continue aging throughout the FIFO wait.
        for index in 0..2 {
            let (mut team, fixture) = prepared_scoped(true);
            if index == 0 {
                team.metadata = Box::new(WithheldMetadata {
                    base: team.metadata,
                    available: companion_available.clone(),
                });
            }
            fifo_teams.push(team);
            fifo_fixtures.push(fixture.unwrap());
        }
    }
    let mut dispatcher = t::Dispatcher::open(&domain).unwrap();
    let ticket = dispatcher.submit(team).unwrap();
    let fifo_tickets = fifo_teams
        .into_iter()
        .map(|team| dispatcher.submit(team).unwrap())
        .collect::<Vec<_>>();
    let deadline = Instant::now() + Duration::from_secs(240);
    let mut operator_sent = false;
    while ticket.state() != t::TicketState::Unknown {
        dispatcher.poll().unwrap();
        if ticket.state() == t::TicketState::Active && !operator_sent {
            operator_sent = dispatcher.controlled_linked_operator(0, &approved).unwrap();
        }
        if two_slot {
            assert_eq!(fifo_tickets[1].state(), t::TicketState::Pending);
            assert_eq!(fifo_fixtures[1].revision(), 0);
        }
        assert_ne!(
            ticket.state(),
            t::TicketState::Finished,
            "initial independent metadata is deliberately unavailable"
        );
        assert!(
            Instant::now() < deadline,
            "linked job must complete inside its original team/source/approval windows"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(
        operator_sent,
        "actual advisory checkpoint and preapproved lineage L-frame required"
    );
    assert!(dispatcher.controlled_child_finalized(0));
    assert!(
        dispatcher.controlled_closed_custody(0),
        "original receipt plus owned Child reap, not result JSON, must supply custody"
    );
    assert_eq!(dispatcher.occupied(), if two_slot { 2 } else { 1 });
    assert!(!probe.armed.get());
    assert!(
        probe.before.get() > 0,
        "actual linked-history callback must run during the first guarded T validation"
    );

    let result = read_owned(&root.join("normal-result.json")).unwrap();
    assert_eq!(result["error"], Value::Null, "{result}");
    assert_eq!(result["accepted"], true, "{result}");
    assert_eq!(result["original_verifier_no_execution"], true, "{result}");
    assert_eq!(result["original_verifier_admission"], false, "{result}");
    let snapshot = t::dispatcher_linked_history_snapshot(
        &root,
        &fixture.as_ref().unwrap().inventory.path,
        &approved,
    )
    .unwrap();
    assert_eq!(snapshot["owner_preserved"], true);
    assert_eq!(snapshot["admissions_spent"], 4);
    assert_eq!(snapshot["checkpoint"]["phase"], "completed");
    assert_eq!(
        snapshot["original_handle"]["plan_ref"],
        snapshot["approved_plan_refs"][0]
    );
    assert_eq!(
        snapshot["checkpoint"]["plan_ref"],
        snapshot["approved_plan_refs"][1]
    );
    assert_eq!(
        snapshot["checkpoint"]["roles"][3]["caller"],
        json!(approved.request.scope.replacement)
    );

    // Compare EVERY historical T native claim to EVERY actual K preparation,
    // including the rejected P0 verifier and the P1 replacement, not just latest
    // roles. These data assertions do not create any settlement authority.
    let native =
        inspect_native_history(&root, &fixture.as_ref().unwrap().d.f.engine.caller().domain)
            .unwrap();
    assert_eq!(native.state.slots.len(), 5);
    let selected_callers = approved
        .plans
        .iter()
        .flat_map(|plan| plan.roles.iter().map(|role| role.caller.clone()))
        .collect::<std::collections::BTreeSet<_>>();
    assert_eq!(
        native
            .state
            .slots
            .keys()
            .cloned()
            .collect::<std::collections::BTreeSet<_>>(),
        selected_callers
    );
    assert_eq!(
        snapshot["checkpoint"]["started_at_unix_ms"],
        snapshot["start_checkpoint"]["started_at_unix_ms"]
    );
    assert_eq!(
        snapshot["checkpoint"]["deadline_unix_ms"],
        snapshot["start_checkpoint"]["deadline_unix_ms"]
    );
    let mut expected = Vec::new();
    for (caller, slot) in &native.state.slots {
        assert!(slot.terminal() || slot.proven_no_execution());
        assert!(slot.claims.is_empty());
        for effect in &slot.effects {
            expected.push(encode(&json!({"caller":caller,"assignment_revision":effect.assignment_revision,"operation":effect.operation,"request_ref":effect.request_ref,"digest":effect.request_sha256})).unwrap());
        }
    }
    let mut actual = snapshot["native_claims"].as_array().unwrap().iter().map(|claim| encode(&json!({"caller":claim["caller"],"assignment_revision":claim["assignment_revision"],"operation":claim["kind"],"request_ref":claim["request_ref"],"digest":claim["request_sha256"]})).unwrap()).collect::<Vec<_>>();
    expected.sort();
    actual.sort();
    assert_eq!(actual.len(), 9);
    assert_eq!(
        actual, expected,
        "complete historical Caller/claim coverage must include P0 and P1"
    );
    let counts = |root: &Path| {
        ["a", "b", "c", "d"].map(|name| {
            ["reserve", "admit", "cancel"].map(|operation| {
                fs::metadata(root.join(format!("normal-invoke-{name}-{operation}")))
                    .map_or(0, |m| m.len())
            })
        })
    };
    let before = counts(&root);
    assert_eq!(before.map(|row| row[0]), [1, 1, 1, 2]);
    assert_eq!(before.map(|row| row[1]), [1, 1, 1, 1]);
    assert_eq!(before.map(|row| row[2]), [0, 0, 0, 0]);

    if two_slot {
        while fifo_tickets[0].state() != t::TicketState::Unknown {
            dispatcher.poll().unwrap();
            assert_ne!(fifo_tickets[0].state(), t::TicketState::Finished);
            assert_ne!(fifo_tickets[0].state(), t::TicketState::Cancelled);
            assert_eq!(fifo_tickets[1].state(), t::TicketState::Pending);
            assert_eq!(dispatcher.occupied(), 2);
            assert_eq!(dispatcher.pending(), 1);
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(dispatcher.controlled_child_finalized(1));
        assert!(dispatcher.controlled_closed_custody(1));
        let result =
            read_owned(&fifo_fixtures[0].d.f.dir.path().join("normal-result.json")).unwrap();
        assert_eq!(result["error"], Value::Null, "{result}");
        assert_eq!(result["accepted"], true, "{result}");
        assert_eq!(dispatcher.pending(), 1);
        assert_eq!(fifo_fixtures[1].revision(), 0);
        assert_eq!(counts(fifo_fixtures[1].d.f.dir.path()), [[0; 3]; 4]);
    }
    let original_custody = dispatcher.controlled_slot_evidence(0);
    let companion_custody = dispatcher.controlled_slot_evidence(1);
    assert_eq!(original_custody["closure_matches"], true);
    assert_eq!(original_custody["closed"]["never_released"], false);
    assert!(native.tip.is_some());
    assert!(!snapshot["tip"].is_null());
    // Raw identity/byte assertions corroborate the already qualified T snapshot;
    // they never construct inventory authority or a post-corruption tip.
    let observe_inventory = || {
        use std::os::unix::fs::MetadataExt;
        let inventory = &fixture.as_ref().unwrap().inventory.path;
        let qa = t::controlled_dispatcher_qa_root().unwrap();
        assert_eq!(inventory.parent(), Some(qa.as_path()));
        assert_eq!(root.parent(), Some(qa.as_path()));
        assert!(!inventory.starts_with(&root));
        assert!(!root.join("queued-t-inventory").exists());
        let identity = |path: &Path, directory: bool| {
            let m = fs::symlink_metadata(path).unwrap();
            assert!(!m.file_type().is_symlink());
            assert_eq!(m.is_dir(), directory);
            assert!(directory || m.is_file());
            assert_eq!(m.uid(), unsafe { libc::geteuid() });
            assert_eq!(m.mode() & 0o7777, if directory { 0o700 } else { 0o600 });
            assert!(directory || m.nlink() == 1);
            json!({"device":m.dev().to_string(),"inode":m.ino().to_string()})
        };
        let directory = identity(inventory, true);
        let catalog_identity = identity(&inventory.join("catalog"), false);
        let log_identity = identity(&inventory.join("ownership.log"), false);
        let catalog_bytes = fs::read(inventory.join("catalog")).unwrap();
        let catalog: Value = serde_json::from_slice(&catalog_bytes).unwrap();
        assert_eq!(catalog["root"], json!(root));
        let workspace = fs::symlink_metadata(&root).unwrap();
        assert!(workspace.is_dir() && !workspace.file_type().is_symlink());
        assert_eq!(workspace.uid(), unsafe { libc::geteuid() });
        assert_eq!(
            catalog["root_identity"],
            json!({"device":workspace.dev().to_string(),"inode":workspace.ino().to_string()})
        );
        assert_eq!(catalog["inventory_identity"], directory);
        assert_eq!(catalog["ownership_log_identity"], log_identity);
        assert_eq!(
            catalog["workspace"],
            json!(approved.plans[0].workspace_binding)
        );
        assert_eq!(
            catalog["authority_id"],
            json!(approved.plans[0].authority_id)
        );
        json!({"selected_path":inventory,"directory_identity":directory,"catalog_identity":catalog_identity,"log_identity":log_identity,"private_external_owned":true,"catalog_sha256":crate::native_delivery::raw_sha256(&catalog_bytes),"ownership_log_sha256":crate::native_delivery::raw_sha256(&fs::read(inventory.join("ownership.log")).unwrap())})
    };
    let journal_leaves = || {
        fs::read_dir(root.join("state/team-controller-v1"))
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| {
                path.extension()
                    .is_some_and(|extension| extension == "json")
            })
            .map(|path| {
                (
                    path.file_name().unwrap().to_owned(),
                    fs::read(&path).unwrap(),
                )
            })
            .collect::<BTreeMap<_, _>>()
    };
    let external_before =
        (fault == LinkedFault::ExternalTInventory).then(|| (observe_inventory(), journal_leaves()));
    available.set(true);
    let settled = dispatcher.try_settle(0);
    let refusal_code = settled.as_ref().err().map(crate::Error::code);
    assert!(
        probe.armed.get(),
        "real independent K inventory must validate before arming final T history callback"
    );
    assert!(
        probe.after.get() > 0,
        "qualified actual linked-history callback must run after K settlement validation"
    );
    if fault == LinkedFault::None {
        settled.unwrap();
        assert_eq!(ticket.state(), t::TicketState::Finished);
        assert_eq!(dispatcher.occupied(), 0);
        assert!(!probe.mutated.get());
    } else {
        assert!(probe.mutated.get());
        if two_slot {
            // S1-S3 require the callback-free consumed-byte conflict, not merely
            // a refusal after reaching the callback (for example, a deadline).
            assert_eq!(refusal_code, Some("read_observation_changed"));
        }
        assert!(settled.is_err());
        assert_eq!(ticket.state(), t::TicketState::Unknown);
        assert_eq!(dispatcher.occupied(), if two_slot { 2 } else { 1 });
        assert!(
            dispatcher.controlled_closed_custody(0),
            "error must retain the original boxed closure token"
        );
        dispatcher.poll().unwrap();
        assert_eq!(dispatcher.occupied(), if two_slot { 2 } else { 1 });
    }
    assert_eq!(
        counts(&root),
        before,
        "settlement/fault handling cannot invoke native work"
    );
    if two_slot {
        assert_eq!(
            probe.before.get(),
            2,
            "one initial load per settlement attempt"
        );
        assert_eq!(
            probe.after.get(),
            1,
            "one final linked callback after genuine K validation"
        );
        assert_eq!(*probe.validated_k_tip.borrow(), native.tip);
        assert_eq!(*probe.final_linked_k_tip.borrow(), native.tip);
        assert_eq!(
            probe.mutations.borrow().len(),
            if fault == LinkedFault::KAndOldT { 2 } else { 1 }
        );
        for mutation in probe.mutations.borrow().iter() {
            assert_ne!(mutation["before_sha256"], mutation["after_sha256"]);
        }
        assert_eq!(dispatcher.controlled_slot_evidence(0), original_custody);
        assert_eq!(dispatcher.controlled_slot_evidence(1), companion_custody);
        assert_eq!(fifo_tickets[1].state(), t::TicketState::Pending);
        assert_eq!(fifo_fixtures[1].revision(), 0);
        assert_eq!(counts(fifo_fixtures[1].d.f.dir.path()), [[0; 3]; 4]);
        let qualified_k_after = if fault != LinkedFault::KAndOldT {
            if fault == LinkedFault::OldT {
                assert_eq!(
                    probe.mutations.borrow()[0]["leaf"],
                    "state/team-controller-v1/000001.json"
                );
            }
            // Fresh qualified K replay/accounting, not an assertion that the
            // fault injector merely intended to leave K alone.
            let after = inspect_native_history(
                &root,
                &fixture.as_ref().unwrap().d.f.engine.caller().domain,
            )
            .unwrap();
            assert_eq!(after.tip, native.tip);
            assert_eq!(after.frames, native.frames);
            assert_eq!(after.bytes, native.bytes);
            assert_eq!(after.time, native.time);
            assert_eq!(after.pending, native.pending);
            assert!(after.entries.keys().eq(native.entries.keys()));
            for (key, original) in &native.entries {
                let current = &after.entries[key];
                assert_eq!(current.stage_bytes, original.stage_bytes, "{key}");
                assert_eq!(current.stage_ref, original.stage_ref, "{key}");
                assert_eq!(current.stage.revision, original.stage.revision, "{key}");
                assert_eq!(current.confirmed, original.confirmed, "{key}");
            }
            json!({"tip":after.tip,"frames":after.frames,"bytes":after.bytes,"time":after.time,"pending":after.pending,"original_stage_bytes_equal":true,"entries":after.entries.iter().map(|(key, entry)| json!({"key":key,"revision":entry.stage.revision,"stage_ref":entry.stage_ref,"confirmed":entry.confirmed,"stage_sha256":crate::native_delivery::raw_sha256(&entry.stage_bytes)})).collect::<Vec<_>>()})
        } else {
            assert!(
                inspect_native_history(
                    &root,
                    &fixture.as_ref().unwrap().d.f.engine.caller().domain
                )
                .is_err(),
                "corrupt K has no qualified after-tip"
            );
            Value::Null
        };
        assert!(
            t::dispatcher_linked_history_snapshot(
                &root,
                &fixture.as_ref().unwrap().inventory.path,
                &approved
            )
            .is_err(),
            "corrupt T has no qualified after-tip"
        );
        let external_inventory_evidence = if let Some((original, leaves)) = external_before {
            let after = observe_inventory();
            let mutations = probe.mutations.borrow();
            let mutation = &mutations[0];
            let log = fixture
                .as_ref()
                .unwrap()
                .inventory
                .path
                .join("ownership.log");
            assert_eq!(mutation["leaf"], json!(log));
            assert_eq!(mutation["opened_identity"], original["log_identity"]);
            assert_eq!(mutation["before_sha256"], original["ownership_log_sha256"]);
            assert_eq!(mutation["after_sha256"], after["ownership_log_sha256"]);
            let mut expected = original.clone();
            expected["ownership_log_sha256"] = after["ownership_log_sha256"].clone();
            assert_eq!(after, expected, "only the selected log bytes may change");
            assert_eq!(
                journal_leaves(),
                leaves,
                "actual T journal leaves must be unchanged"
            );
            assert!(!leaves.is_empty());
            json!({"selected_before":original,"qualified_before_tip":snapshot["tip"],"selected_after_raw":after,"qualified_inventory_after":"unavailable: external inventory corruption refused","journal_leaves_unchanged":true,"journal_leaves":leaves.iter().map(|(name, bytes)| json!({"name":name,"sha256":crate::native_delivery::raw_sha256(bytes)})).collect::<Vec<_>>()})
        } else {
            Value::Null
        };
        let companion_before = counts(fifo_fixtures[0].d.f.dir.path());
        companion_available.set(true);
        dispatcher.try_settle(1).unwrap();
        assert_eq!(fifo_tickets[0].state(), t::TicketState::Finished);
        assert_eq!(dispatcher.occupied(), 1);
        assert_eq!(dispatcher.pending(), 1);
        assert_eq!(counts(fifo_fixtures[0].d.f.dir.path()), companion_before);
        assert_eq!(dispatcher.controlled_slot_evidence(0), original_custody);
        assert!(dispatcher.controlled_slot_evidence(1)["stored_fence"].is_null());
        dispatcher.poll().unwrap();
        assert_eq!(fifo_tickets[1].state(), t::TicketState::Starting);
        assert_eq!(dispatcher.pending(), 0);
        assert_eq!(dispatcher.occupied(), 2);
        let third_fence = dispatcher.controlled_slot_evidence(1);
        assert!(
            third_fence["stored_fence"]["generation"].as_u64().unwrap()
                > companion_custody["stored_fence"]["generation"]
                    .as_u64()
                    .unwrap()
        );
        assert_ne!(
            third_fence["stored_fence"]["selection"],
            companion_custody["stored_fence"]["selection"]
        );
        assert_eq!(
            third_fence["stored_fence"]["root"],
            json!(fifo_fixtures[1].d.f.dir.path())
        );
        while fifo_tickets[1].state() != t::TicketState::Finished {
            dispatcher.poll().unwrap();
            assert_wait_target(
                &dispatcher,
                1,
                fifo_tickets[1].state(),
                fifo_fixtures[1].d.f.dir.path(),
                fifo_tickets[1].state() == t::TicketState::Finished,
                "third FIFO job really finishes through the other slot",
            );
            assert_eq!(dispatcher.controlled_slot_evidence(0), original_custody);
            assert_eq!(ticket.state(), t::TicketState::Unknown);
            assert_eq!(counts(&root), before);
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
        }
        let result =
            read_owned(&fifo_fixtures[1].d.f.dir.path().join("normal-result.json")).unwrap();
        assert_eq!(result["error"], Value::Null, "{result}");
        assert_eq!(result["accepted"], true, "{result}");
        assert_eq!(result["admit_invocations"], json!([1, 1, 1, 1]), "{result}");
        assert_eq!(result["cleanup"]["joined"], true, "{result}");
        assert!(fifo_fixtures[1].closed.get());
        assert_eq!(dispatcher.pending(), 0);
        assert_eq!(dispatcher.occupied(), 1);
        assert_eq!(dispatcher.controlled_slot_evidence(0), original_custody);
        assert!(dispatcher.controlled_slot_evidence(1)["stored_fence"].is_null());
        eprintln!(
            "{}_EVIDENCE={}",
            match fault {
                LinkedFault::KAndOldT => "S1",
                LinkedFault::OldT => "S2",
                LinkedFault::ExternalTInventory => "S3",
                LinkedFault::None => unreachable!(),
            },
            json!({"refusal_code":refusal_code,"qualified_before":{"k_tip":native.tip,"t_tip":snapshot["tip"]},"k_validated_tip":*probe.validated_k_tip.borrow(),"final_linked_k_tip":*probe.final_linked_k_tip.borrow(),"qualified_after_tips":{"k":qualified_k_after,"t":if fault == LinkedFault::ExternalTInventory { "unavailable: selected external inventory corruption refused" } else { "unavailable: actual earlier consumed T corruption refused" }},"external_inventory":external_inventory_evidence,"mutations":*probe.mutations.borrow(),"faulted_slot_before_and_after":original_custody,"companion_before":companion_custody,"third_activation":third_fence,"initial_t_callbacks":probe.before.get(),"final_t_callbacks":probe.after.get(),"faulted_scope_invocations_before_and_after":before,"companion_invocations_before_and_after":companion_before,"third_invocations":counts(fifo_fixtures[1].d.f.dir.path()),"occupied_after":dispatcher.occupied(),"pending_after":dispatcher.pending()})
        );
        for fixture in &mut fifo_fixtures {
            fixture.allow_cleanup();
        }
    }
    fixture.as_mut().unwrap().allow_cleanup();
}

#[test]
fn dispatcher_queued_linked_replacement_input_substitution_refuses_before_run() {
    let parent = tempfile::tempdir().unwrap();
    let domain = t::SelectedDomain::enroll(
        &parent.path().join("domain"),
        rf("explicit-linked-test-domain"),
    )
    .unwrap();
    let (team, mut fixture, _) = prepared_selected(true, 20, None);
    let root = team.workspace_root().to_path_buf();
    let mut dispatcher = t::Dispatcher::open(&domain).unwrap();
    let ticket = dispatcher.submit(team).unwrap();
    let path = root.join("normal-replacement-runtime.json");
    let mut substituted = read_owned(&path).unwrap();
    substituted["reserve_request"]["request_id"] = json!("unapproved-replacement-request");
    write_owned(&path, &substituted);
    dispatcher.poll().unwrap();
    assert_eq!(ticket.state(), t::TicketState::Cancelled);
    assert_eq!(dispatcher.occupied(), 0);
    assert_eq!(fixture.as_ref().unwrap().revision(), 0);
    assert!(!root.join("foundation-released").exists());
    fixture.as_mut().unwrap().allow_cleanup();
}
#[test]
fn dispatcher_queued_linked_normal_rework_preserves_owner_four_admits_and_clears_fence() {
    queued_linked_case(LinkedFault::None);
}
#[test]
fn dispatcher_queued_linked_final_history_callback_mutates_k_and_old_t_holds_fence() {
    queued_linked_case(LinkedFault::KAndOldT);
}
#[test]
fn dispatcher_queued_linked_final_history_callback_mutates_old_t_holds_fence() {
    queued_linked_case(LinkedFault::OldT);
}
#[test]
fn dispatcher_queued_linked_final_history_callback_mutates_external_t_inventory_holds_fence() {
    queued_linked_case(LinkedFault::ExternalTInventory);
}
#[test]
fn dispatcher_final_t_callback_cannot_replace_k_or_already_consumed_t_observations() {
    for fault in [
        "k-and-earlier-t",
        "earlier-t-frame",
        "t-frame-privacy",
        "external-t-inventory",
        "external-t-catalog",
        "external-t-namespace",
        "external-k-inventory",
    ] {
        t::controlled_dispatcher_qa_root().unwrap();
        let (mut fixture, root, plan) = prepare_normal_case(true, 0);
        fixture.d.initialize();
        t::exercise_dispatcher_final_callback(&root, plan, &fixture.d.f.engine, fault);
    }
}

#[test]
fn dispatcher_same_owner_unknown_settles_after_new_qualified_terminal_import_without_invocations() {
    let parent = tempfile::tempdir().unwrap();
    let domain =
        t::SelectedDomain::enroll(&parent.path().join("domain"), rf("storage-domain")).unwrap();
    let mut dispatcher = t::Dispatcher::open(&domain).unwrap();
    let (mut team, mut fixture) = prepared_scoped(true);
    let root = team.workspace_root().to_path_buf();
    let available = Rc::new(Cell::new(false));
    team.metadata = Box::new(WithheldMetadata {
        base: team.metadata,
        available: available.clone(),
    });
    let ticket = dispatcher.submit(team).unwrap();
    let deadline = Instant::now() + Duration::from_secs(240);
    while ticket.state() != t::TicketState::Unknown {
        dispatcher.poll().unwrap();
        assert_ne!(ticket.state(), t::TicketState::Finished);
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(
        dispatcher.controlled_closed_custody(0),
        "must retain actual joined original scope, not reconstruct it later"
    );
    assert_eq!(
        read_owned(&root.join("normal-result.json")).unwrap()["accepted"],
        true
    );
    let counts = || {
        ["a", "b", "c", "d"].map(|name| {
            ["reserve", "admit", "cancel"].map(|operation| {
                fs::metadata(root.join(format!("normal-invoke-{name}-{operation}")))
                    .map_or(0, |m| m.len())
            })
        })
    };
    let before = counts();
    let selected_domain = &fixture.as_ref().unwrap().d.f.engine.caller().domain;
    let tip = inspect_native_history(&root, selected_domain).unwrap().tip;
    import_new_qualified_terminal_observation(&root, selected_domain);
    assert_ne!(
        inspect_native_history(&root, selected_domain).unwrap().tip,
        tip
    );
    assert_eq!(counts(), before);
    assert_eq!(dispatcher.occupied(), 1);
    available.set(true);
    dispatcher.try_settle(0).unwrap();
    assert_eq!(ticket.state(), t::TicketState::Finished);
    assert_eq!(dispatcher.occupied(), 0);
    assert_eq!(counts(), before);
    fixture.as_mut().unwrap().allow_cleanup();
}
#[test]
fn dispatcher_single_queued_normal_job_accepts_and_clears_fence() {
    let parent = tempfile::tempdir().unwrap();
    let domain = t::SelectedDomain::enroll(
        &parent.path().join("domain"),
        rf("explicit-single-job-test-domain"),
    )
    .unwrap();
    let (team, mut fixture) = prepared_scoped(true);
    let root = team.workspace_root().to_path_buf();
    let mut dispatcher = t::Dispatcher::open(&domain).unwrap();
    let ticket = dispatcher.submit(team).unwrap();
    assert_eq!(ticket.state(), t::TicketState::Pending);
    assert_eq!(fixture.as_ref().unwrap().revision(), 0);
    assert_eq!(dispatcher.occupied(), 0);
    assert!(!root.join("foundation-released").exists());
    let deadline = Instant::now() + Duration::from_secs(240);
    while ticket.state() != t::TicketState::Finished {
        dispatcher.poll().unwrap();
        assert_wait_target(
            &dispatcher,
            0,
            ticket.state(),
            &root,
            ticket.state() == t::TicketState::Finished,
            "single normal job Finished with actual fence clear",
        );
        assert!(dispatcher.occupied() <= 1);
        assert!(
            Instant::now() < deadline,
            "single job must finish inside its original policies"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    let result = read_owned(&root.join("normal-result.json")).unwrap();
    assert_eq!(result["error"], Value::Null, "{result}");
    assert_eq!(result["accepted"], true, "{result}");
    assert_eq!(result["contributions"], 2, "{result}");
    assert_eq!(result["decisions"], 2, "{result}");
    assert_eq!(result["admit_invocations"], json!([1, 1, 1, 1]), "{result}");
    assert_eq!(result["cleanup"]["joined"], true, "{result}");
    assert!(
        fixture.as_ref().unwrap().closed.get(),
        "actual ResourceJoin receipt and owned Child reap must reach the typed custody callback"
    );
    assert!(ticket.timings().activation_to_settled_us.is_some());
    assert_eq!(dispatcher.pending(), 0);
    assert_eq!(
        dispatcher.occupied(),
        0,
        "Finished requires actual guarded K/T fence clear, not a result flag"
    );
    fixture.as_mut().unwrap().allow_cleanup();
}

#[test]
fn dispatcher_real_four_independent_four_role_jobs_roll_fifo_in_two_durable_slots() {
    let parent = tempfile::tempdir().unwrap();
    let domain = t::SelectedDomain::enroll(
        &parent.path().join("selected-host-domain"),
        rf("explicit-test-storage-domain"),
    )
    .unwrap();
    let mut dispatcher = t::Dispatcher::open(&domain).unwrap();
    let preparation_started = Instant::now();
    let mut teams = Vec::new();
    let mut fixtures = Vec::new();
    for _ in 0..4 {
        let (team, fixture) = prepared_scoped(true);
        fixtures.push(fixture.unwrap());
        teams.push(team);
    }
    let preparation_elapsed = preparation_started.elapsed();
    // All typed jobs are ready before the user burst. Their original capture
    // clocks keep aging; no enrollment, approval or source window is rebased.
    let burst_started = Instant::now();
    let mut tickets = Vec::new();
    let mut submissions = Vec::new();
    for team in teams {
        let started = Instant::now();
        tickets.push(dispatcher.submit(team).unwrap());
        submissions.push((started, Instant::now()));
    }
    assert_eq!(dispatcher.occupied(), 0);
    assert_eq!(dispatcher.pending(), 4);
    let end = Instant::now() + Duration::from_secs(480);
    let mut order = Vec::new();
    let mut seen = [false; 4];
    let mut maximum = 0;
    while tickets
        .iter()
        .any(|ticket| ticket.state() != t::TicketState::Finished)
    {
        dispatcher.poll().unwrap();
        maximum = maximum.max(dispatcher.occupied());
        assert!(dispatcher.occupied() <= 2);
        for (index, ticket) in tickets.iter().enumerate() {
            if !seen[index] && ticket.state() != t::TicketState::Pending {
                seen[index] = true;
                order.push(index);
            }
            assert!(
                !matches!(
                    ticket.state(),
                    t::TicketState::Unknown | t::TicketState::Cancelled
                ),
                "actual closure+full K/T settlement required; no phantom success: {index:?} {:?}",
                ticket.state()
            );
        }
        assert!(
            Instant::now() < end,
            "real queued workload did not finish under original per-team policies"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(order, vec![0, 1, 2, 3]);
    assert_eq!(maximum, 2);
    assert_eq!(dispatcher.occupied(), 0);
    assert_eq!(dispatcher.pending(), 0);
    for fixture in &mut fixtures {
        let result = read_owned(&fixture.d.f.dir.path().join("normal-result.json")).unwrap();
        assert_eq!(result["error"], Value::Null, "{result}");
        assert_eq!(result["accepted"], true, "{result}");
        assert_eq!(result["contributions"], 2, "{result}");
        assert_eq!(result["decisions"], 2, "{result}");
        assert_eq!(result["admit_invocations"], json!([1, 1, 1, 1]), "{result}");
        assert_eq!(result["directory_exec_probe"], true, "{result}");
        assert_eq!(result["cleanup"]["joined"], true, "{result}");
        fixture.allow_cleanup();
    }
    let first_activation = tickets
        .iter()
        .map(|ticket| ticket.timings().activated_at.unwrap())
        .min()
        .unwrap();
    let last_submission = submissions.last().unwrap().1;
    assert!(
        last_submission <= first_activation,
        "the complete submission burst must precede the first activation"
    );
    eprintln!("FIXTURE_PREPARATION_US={}", preparation_elapsed.as_micros());
    for (index, (ticket, (submitted_at, submission_completed_at))) in
        tickets.into_iter().zip(submissions).enumerate()
    {
        let times = ticket.timings();
        assert!(
            times.enqueue_to_activation_us.is_some()
                && times.activation_to_handle_us.is_some()
                && times.activation_to_settled_us.is_some()
        );
        let activated_at = times.activated_at.unwrap();
        eprintln!(
            "TICKET={index} SUBMISSION_STARTED_US={} SUBMISSION_COMPLETED_US={} ACTIVATION_US={} QUEUE_WAIT_US={} SUBMISSION_VALIDATION_US={} ENQUEUE_TO_ACTIVATION_US={:?} ACTIVATION_TO_HANDLE_US={:?} ACTIVATION_TO_SETTLED_US={:?}",
            submitted_at.duration_since(burst_started).as_micros(),
            submission_completed_at
                .duration_since(burst_started)
                .as_micros(),
            activated_at.duration_since(burst_started).as_micros(),
            activated_at.duration_since(submitted_at).as_micros(),
            submission_completed_at
                .duration_since(submitted_at)
                .as_micros(),
            times.enqueue_to_activation_us,
            times.activation_to_handle_us,
            times.activation_to_settled_us
        );
    }
}
#[test]
fn dispatcher_busy_workspace_head_preserves_fifo_without_spending_a_fence() {
    let parent = tempfile::tempdir().unwrap();
    let domain =
        t::SelectedDomain::enroll(&parent.path().join("domain"), rf("storage-domain")).unwrap();
    let mut dispatcher = t::Dispatcher::open(&domain).unwrap();
    let team = prepared();
    let lock = team.controlled_workspace_lock().unwrap();
    let first = dispatcher.submit(team).unwrap();
    let second = dispatcher.submit(prepared()).unwrap();
    dispatcher.poll().unwrap();
    assert_eq!(dispatcher.occupied(), 0);
    assert_eq!(dispatcher.pending(), 2);
    assert_eq!(first.state(), t::TicketState::Pending);
    assert_eq!(second.state(), t::TicketState::Pending);
    first.cancel();
    second.cancel();
    drop(lock);
    dispatcher.poll().unwrap();
    assert_eq!(dispatcher.occupied(), 0);
    assert_eq!(dispatcher.pending(), 0);
}
#[test]
fn dispatcher_pending_cancel_never_claims_or_invokes_and_queue_limit_is_eight() {
    let parent = tempfile::tempdir().unwrap();
    let domain =
        t::SelectedDomain::enroll(&parent.path().join("domain"), rf("storage-domain")).unwrap();
    let mut dispatcher = t::Dispatcher::open(&domain).unwrap();
    let mut tickets = Vec::new();
    for _ in 0..8 {
        tickets.push(dispatcher.submit(prepared()).unwrap());
    }
    let overflow = dispatcher.submit(prepared());
    assert_eq!(overflow.err().unwrap().code(), "dispatcher_queue_full");
    for ticket in &tickets {
        ticket.cancel();
    }
    dispatcher.poll().unwrap();
    assert_eq!(dispatcher.pending(), 0);
    assert_eq!(dispatcher.occupied(), 0);
    for ticket in tickets {
        assert_eq!(ticket.state(), t::TicketState::Cancelled);
    }
}
#[test]
fn dispatcher_original_queued_policy_ages_and_changed_source_refuses_before_run() {
    for expired in [false, true] {
        let parent = tempfile::tempdir().unwrap();
        let domain =
            t::SelectedDomain::enroll(&parent.path().join("domain"), rf("storage-domain")).unwrap();
        let mut dispatcher = t::Dispatcher::open(&domain).unwrap();
        let team = prepared();
        let root = team.workspace_root().to_path_buf();
        let ticket = dispatcher.submit(team).unwrap();
        if expired {
            dispatcher.controlled_expire_pending(0);
        } else {
            fs::write(root.join("a/a"), b"changed original source").unwrap();
        }
        dispatcher.poll().unwrap();
        assert_eq!(dispatcher.occupied(), 0);
        assert_eq!(dispatcher.pending(), 0);
        assert_eq!(ticket.state(), t::TicketState::Cancelled);
        assert!(!root.join("foundation-released").exists());
    }
}
#[test]
fn dispatcher_actual_starting_cancel_before_latch_is_not_released_false_guess() {
    let parent = tempfile::tempdir().unwrap();
    let domain =
        t::SelectedDomain::enroll(&parent.path().join("domain"), rf("storage-domain")).unwrap();
    let mut dispatcher = t::Dispatcher::open(&domain).unwrap();
    let (team, mut fixture) = prepared_scoped(true);
    let root = team.workspace_root().to_path_buf();
    let ticket = dispatcher.submit(team).unwrap();
    dispatcher.poll().unwrap();
    assert_eq!(ticket.state(), t::TicketState::Starting);
    assert_eq!(dispatcher.occupied(), 1);
    let ticket = std::thread::spawn(move || {
        ticket.cancel();
        ticket
    })
    .join()
    .unwrap();
    let deadline = Instant::now() + Duration::from_secs(15);
    while ticket.state() != t::TicketState::Finished {
        dispatcher.poll().unwrap();
        assert!(
            Instant::now() < deadline,
            "positive never-attempted/inert-child history proof required, not released=false"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(dispatcher.occupied(), 0);
    assert!(!root.join("foundation-released").exists());
    assert!(!root.join("normal-overlap").exists());
    fixture.as_mut().unwrap().allow_cleanup();
}
#[test]
fn dispatcher_owner_loss_before_latch_retains_cold_occupancy_without_live_custody() {
    let parent = tempfile::tempdir().unwrap();
    let domain =
        t::SelectedDomain::enroll(&parent.path().join("domain"), rf("storage-domain")).unwrap();
    let (team, mut fixture) = prepared_scoped(true);
    let root = team.workspace_root().to_path_buf();
    let mut dispatcher = t::Dispatcher::open(&domain).unwrap();
    let ticket = dispatcher.submit(team).unwrap();
    let (second, mut second_fixture) = prepared_scoped(true);
    let second = dispatcher.submit(second).unwrap();
    let pending = dispatcher.submit(prepared()).unwrap();
    dispatcher.poll().unwrap();
    assert_eq!(ticket.state(), t::TicketState::Starting);
    assert_eq!(second.state(), t::TicketState::Pending);
    assert_eq!(pending.state(), t::TicketState::Pending);
    // No readiness polling or latch write has occurred. Drop closes and reaps
    // these inert original Children; it does not turn that into settlement.
    drop(dispatcher);
    assert_eq!(ticket.state(), t::TicketState::Unknown);
    assert_eq!(second.state(), t::TicketState::Cancelled);
    assert_eq!(pending.state(), t::TicketState::Cancelled);
    assert!(!root.join("foundation-released").exists());
    // Both original Children were reaped by Drop without any latch attempt.
    fixture.as_mut().unwrap().allow_cleanup();
    second_fixture.as_mut().unwrap().allow_cleanup();
    let mut cold = t::Dispatcher::open(&domain).unwrap();
    assert_eq!(cold.occupied(), 1);
    assert_eq!(cold.pending(), 0);
    assert_eq!(
        cold.try_settle(0).unwrap_err().code(),
        "dispatcher_no_live_custody"
    );
    cold.poll().unwrap();
    assert_eq!(cold.occupied(), 1);
}
#[test]
fn dispatcher_duplicate_selected_workspace_is_rejected_without_run() {
    let parent = tempfile::tempdir().unwrap();
    let domain =
        t::SelectedDomain::enroll(&parent.path().join("domain"), rf("storage-domain")).unwrap();
    let (team, fixture) = prepared_scoped(true);
    let mut fixture = fixture.unwrap();
    let duplicate = reselect(&fixture);
    let mut dispatcher = t::Dispatcher::open(&domain).unwrap();
    let ticket = dispatcher.submit(team).unwrap();
    assert_eq!(
        dispatcher.submit(duplicate).err().unwrap().code(),
        "dispatcher_duplicate_selection"
    );
    assert_eq!(fixture.revision(), 0);
    assert_eq!(dispatcher.occupied(), 0);
    ticket.cancel();
    dispatcher.poll().unwrap();
    assert_eq!(dispatcher.pending(), 0);
    fixture.allow_cleanup();
}
#[test]
fn dispatcher_active_cancel_is_deny_only_and_native_unknown_keeps_occupancy() {
    let parent = tempfile::tempdir().unwrap();
    let domain =
        t::SelectedDomain::enroll(&parent.path().join("domain"), rf("storage-domain")).unwrap();
    let mut dispatcher = t::Dispatcher::open(&domain).unwrap();
    let (team, mut fixture) = prepared_case(true, 150);
    let root = team.workspace_root().to_path_buf();
    let ticket = dispatcher.submit(team).unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    while !root.join("dispatcher-native-running-imported").exists() {
        dispatcher.poll().unwrap();
        assert_wait_target(
            &dispatcher,
            0,
            ticket.state(),
            &root,
            root.join("dispatcher-native-running-imported").exists(),
            "committed Native Admit/running imports",
        );
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(1));
    }
    let history =
        inspect_native_history(&root, &fixture.as_ref().unwrap().d.f.engine.caller().domain)
            .unwrap();
    let slot = history.state.slot(&who("a")).unwrap();
    assert!(slot.facts.admission.is_some());
    assert_eq!(slot.facts.observation.as_ref().unwrap()["state"], "running");
    assert!(!slot.terminal());
    let start = Instant::now();
    let ticket = std::thread::spawn(move || {
        ticket.cancel();
        ticket
    })
    .join()
    .unwrap();
    assert!(start.elapsed() < Duration::from_secs(1));
    assert_eq!(dispatcher.occupied(), 1);
    let end = Instant::now() + Duration::from_secs(125);
    while ticket.state() != t::TicketState::Unknown {
        dispatcher.poll().unwrap();
        assert_ne!(
            ticket.state(),
            t::TicketState::Finished,
            "running native claim must hold its fence"
        );
        assert!(Instant::now() < end);
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(dispatcher.occupied(), 1);
    assert!(dispatcher.controlled_closed_custody(0));
    assert!(dispatcher.try_settle(0).is_err());
    assert_eq!(dispatcher.occupied(), 1);
    assert_eq!(
        fs::metadata(root.join("normal-invoke-a-admit"))
            .unwrap()
            .len(),
        1
    );
    fixture.as_mut().unwrap().allow_cleanup();
}

#[test]
fn dispatcher_pending_flow_plan_question_substitution_refuses_before_native_effects() {
    let parent = tempfile::tempdir().unwrap();
    let domain =
        t::SelectedDomain::enroll(&parent.path().join("domain"), rf("storage-domain")).unwrap();
    let mut dispatcher = t::Dispatcher::open(&domain).unwrap();
    let (team, mut fixture) = prepared_scoped(true);
    let root = team.workspace_root().to_path_buf();
    let ticket = dispatcher.submit(team).unwrap();
    let mut plans = read_owned(&root.join("flow-plans.json")).unwrap();
    plans["a"]["question"] = json!("substituted while queued");
    write_owned(&root.join("flow-plans.json"), &plans);
    dispatcher.poll().unwrap();
    assert_eq!(ticket.state(), t::TicketState::Cancelled);
    assert_eq!(dispatcher.occupied(), 0);
    assert_eq!(fixture.as_ref().unwrap().revision(), 0);
    assert!(!root.join("foundation-released").exists());
    fixture.as_mut().unwrap().allow_cleanup();
}
#[test]
fn dispatcher_late_reservation_budget_never_starts_run_or_native_effects() {
    let parent = tempfile::tempdir().unwrap();
    let domain =
        t::SelectedDomain::enroll(&parent.path().join("domain"), rf("storage-domain")).unwrap();
    let mut dispatcher = t::Dispatcher::open(&domain).unwrap();
    let (team, mut fixture) = prepared_scoped(true);
    let root = team.workspace_root().to_path_buf();
    let ticket = dispatcher.submit(team).unwrap();
    dispatcher.controlled_cut_reservation_budget();
    assert_eq!(
        dispatcher.poll().unwrap_err().code(),
        "dispatcher_fence_uncertain"
    );
    assert_eq!(ticket.state(), t::TicketState::Unknown);
    assert_eq!(fixture.as_ref().unwrap().revision(), 0);
    assert!(!root.join("foundation-released").exists());
    assert_eq!(
        fs::read_dir(root.join("state/team-controller-v1"))
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.path().extension().is_some_and(|s| s == "json"))
            .count(),
        0
    );
    assert!(dispatcher.poll().is_err());
    drop(dispatcher);
    assert!(t::Dispatcher::open(&domain).is_err());
    fixture.as_mut().unwrap().allow_cleanup();
}
#[test]
fn dispatcher_owner_loss_after_actual_native_running_keeps_two_fences_and_discards_third() {
    let parent = tempfile::tempdir().unwrap();
    let domain =
        t::SelectedDomain::enroll(&parent.path().join("domain"), rf("storage-domain")).unwrap();
    let mut dispatcher = t::Dispatcher::open(&domain).unwrap();
    let (team, mut fixture) = prepared_case(true, 150);
    let root = team.workspace_root().to_path_buf();
    // Prepare the later intents before starting the first job. Their original
    // capture clocks keep aging; no fixture construction runs in its held unit.
    let (second_team, mut second_fixture) = prepared_scoped(true);
    let (third_team, mut third_fixture) = prepared_scoped(true);
    let third_root = third_team.workspace_root().to_path_buf();
    let ticket = dispatcher.submit(team).unwrap();
    let deadline = Instant::now() + Duration::from_secs(125);
    while !root.join("dispatcher-native-running-imported").exists() {
        dispatcher.poll().unwrap();
        assert_wait_target(
            &dispatcher,
            0,
            ticket.state(),
            &root,
            root.join("dispatcher-native-running-imported").exists(),
            "committed Native Admit/running imports before owner loss",
        );
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(1));
    }
    let history =
        inspect_native_history(&root, &fixture.as_ref().unwrap().d.f.engine.caller().domain)
            .unwrap();
    let slot = history.state.slot(&who("a")).unwrap();
    assert!(slot.facts.admission.is_some());
    assert_eq!(slot.facts.observation.as_ref().unwrap()["state"], "running");
    let second = dispatcher.submit(second_team).unwrap();
    let third = dispatcher.submit(third_team).unwrap();
    dispatcher.poll().unwrap();
    assert_eq!(second.state(), t::TicketState::Starting);
    assert_eq!(third.state(), t::TicketState::Pending);
    assert_eq!(ticket.state(), t::TicketState::Active);
    assert!(
        dispatcher.controlled_child_alive(0),
        "owner loss must hit the actual admitted/running controller, not an already exited child"
    );
    drop(dispatcher); // Retires original IPC, joins local resources, never settles.
    assert_eq!(ticket.state(), t::TicketState::Unknown);
    assert_eq!(second.state(), t::TicketState::Unknown);
    assert_eq!(third.state(), t::TicketState::Cancelled);
    assert!(!third_root.join("foundation-released").exists());
    assert_eq!(third_fixture.as_ref().unwrap().revision(), 0);
    let mut cold = t::Dispatcher::open(&domain).unwrap();
    assert_eq!(cold.occupied(), 2);
    assert!(cold.try_settle(0).is_err());
    cold.poll().unwrap();
    assert_eq!(cold.occupied(), 2);
    // Local original receipt consumed only for teardown, not native terminal
    // proof, fence release, a published-report claim or cold reconstruction.
    assert!(fixture.as_ref().unwrap().closed.get());
    fixture.as_mut().unwrap().allow_cleanup();
    second_fixture.as_mut().unwrap().allow_cleanup();
    third_fixture.as_mut().unwrap().allow_cleanup();
}

#[test]
fn dispatcher_original_epoch_retirement_after_activation_refuses_child_delegation() {
    let parent = tempfile::tempdir().unwrap();
    let domain =
        t::SelectedDomain::enroll(&parent.path().join("domain"), rf("storage-domain")).unwrap();
    let mut dispatcher = t::Dispatcher::open(&domain).unwrap();
    let (team, mut fixture) = prepared_case(true, 153);
    let root = team.workspace_root().to_path_buf();
    let ticket = dispatcher.submit(team).unwrap();
    let deadline = Instant::now() + Duration::from_secs(15);
    while !root.join("dispatcher-before-delegation").exists() {
        dispatcher.poll().unwrap();
        assert_wait_target(
            &dispatcher,
            0,
            ticket.state(),
            &root,
            root.join("dispatcher-before-delegation").exists(),
            "authenticated child before delegation",
        );
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(ticket.state(), t::TicketState::Active);
    dispatcher.controlled_retire_original(0);
    fs::write(
        root.join("dispatcher-delegation-go"),
        b"deny-only continuation after actual issuer retirement",
    )
    .unwrap();
    let deadline = Instant::now() + Duration::from_secs(15);
    while ticket.state() != t::TicketState::Unknown || !dispatcher.controlled_child_finalized(0) {
        dispatcher.poll().unwrap();
        assert!(
            Instant::now() < deadline,
            "released but never-delegated child must finalize without inventing resource-join proof"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(fixture.as_ref().unwrap().revision(), 0);
    assert!(root.join("foundation-released").exists());
    assert!(!root.join("normal-invoke-a-reserve").exists());
    assert_eq!(dispatcher.occupied(), 1);
    assert!(!dispatcher.controlled_closed_custody(0));
    fixture.as_mut().unwrap().allow_cleanup();
}

#[test]
fn dispatcher_cold_same_workspace_head_cannot_spend_a_second_fence_or_run() {
    let parent = tempfile::tempdir().unwrap();
    let domain =
        t::SelectedDomain::enroll(&parent.path().join("domain"), rf("storage-domain")).unwrap();
    let (team, mut fixture) = prepared_scoped(true);
    let mut first = t::Dispatcher::open(&domain).unwrap();
    first.submit(team).unwrap();
    first.poll().unwrap();
    drop(first); // Original inert Child reaped; durable UNKNOWN is not live custody.
    let mut cold = t::Dispatcher::open(&domain).unwrap();
    let team = reselect(fixture.as_ref().unwrap());
    let ticket = cold.submit(team).unwrap();
    cold.poll().unwrap();
    assert_eq!(cold.occupied(), 1);
    assert_eq!(cold.pending(), 1);
    assert_eq!(ticket.state(), t::TicketState::Pending);
    assert_eq!(fixture.as_ref().unwrap().revision(), 0);
    assert!(cold.try_settle(0).is_err());
    ticket.cancel();
    cold.poll().unwrap();
    fixture.as_mut().unwrap().allow_cleanup();
}

#[test]
fn dispatcher_expired_busy_head_is_removed_before_workspace_and_capacity_checks() {
    let parent = tempfile::tempdir().unwrap();
    let domain =
        t::SelectedDomain::enroll(&parent.path().join("domain"), rf("storage-domain")).unwrap();
    let mut dispatcher = t::Dispatcher::open(&domain).unwrap();
    let (team, mut fixture) = prepared_scoped(true);
    let lock = team.controlled_workspace_lock().unwrap();
    let ticket = dispatcher.submit(team).unwrap();
    dispatcher.controlled_expire_pending(0);
    dispatcher.poll().unwrap();
    assert_eq!(ticket.state(), t::TicketState::Cancelled);
    assert_eq!(dispatcher.pending(), 0);
    assert_eq!(dispatcher.occupied(), 0);
    drop(lock);
    fixture.as_mut().unwrap().allow_cleanup();
}

#[test]
fn dispatcher_second_delayed_start_does_not_age_an_unpolled_first_handshake() {
    let parent = tempfile::tempdir().unwrap();
    let domain =
        t::SelectedDomain::enroll(&parent.path().join("domain"), rf("storage-domain")).unwrap();
    let mut dispatcher = t::Dispatcher::open(&domain).unwrap();
    let first_team = prepared();
    let first_root = first_team.workspace_root().to_path_buf();
    let first = dispatcher.submit(first_team).unwrap();
    let mut team = prepared();
    team.selection = team
        .selection
        .controlled_start_delay(Duration::from_millis(3100));
    let second = dispatcher.submit(team).unwrap();
    dispatcher.poll().unwrap();
    assert_eq!(second.state(), t::TicketState::Pending);
    let deadline = Instant::now() + Duration::from_secs(15);
    while first.state() == t::TicketState::Starting {
        dispatcher.poll().unwrap();
        assert_wait_target(
            &dispatcher,
            0,
            first.state(),
            &first_root,
            first.state() == t::TicketState::Active,
            "first handshake Active before second start",
        );
        assert_eq!(second.state(), t::TicketState::Pending);
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(first.state(), t::TicketState::Active);
    dispatcher.poll().unwrap();
    assert_eq!(second.state(), t::TicketState::Unknown);
    assert_eq!(first.state(), t::TicketState::Active);
    first.cancel();
    let deadline = Instant::now() + Duration::from_secs(125);
    while first.state() != t::TicketState::Finished && !dispatcher.controlled_closed_custody(0) {
        dispatcher.poll().unwrap();
        assert_wait_target(
            &dispatcher,
            0,
            first.state(),
            &first_root,
            first.state() == t::TicketState::Finished || dispatcher.controlled_closed_custody(0),
            "original joined resource custody after first-job cancellation",
        );
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn dispatcher_six_fd_collision_exec_privacy_and_same_ofd_batch_lock() {
    if std::env::var_os("COVEN_QA_DISPATCHER_FD_CASE").is_none() {
        t::controlled_dispatcher_qa_root().unwrap();
        // Collision injection must not overwrite descriptors of another test
        // thread. The actual workload/assertions below run in an isolated exec.
        struct OwnedCase(std::process::Child);
        impl Drop for OwnedCase {
            fn drop(&mut self) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }
        let mut child = OwnedCase(std::process::Command::new("/proc/self/exe").args(["--exact", "coordination::native::tests::durable::imports::services::controller_run::dispatcher_cases::dispatcher_six_fd_collision_exec_privacy_and_same_ofd_batch_lock", "--nocapture", "--test-threads=1"]).env("COVEN_QA_DISPATCHER_FD_CASE", "1").spawn().unwrap());
        let deadline = Instant::now() + Duration::from_secs(250);
        loop {
            if let Some(status) = child.0.try_wait().unwrap() {
                assert!(status.success());
                return;
            }
            assert!(
                Instant::now() < deadline,
                "isolated collision workload deadline"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    let parent = tempfile::tempdir().unwrap();
    let domain =
        t::SelectedDomain::enroll(&parent.path().join("domain"), rf("storage-domain")).unwrap();
    let mut dispatcher = t::Dispatcher::open(&domain).unwrap();
    let (mut team, mut fixture) = prepared_scoped(true);
    let root = team.workspace_root().to_path_buf();
    team.selection = team.selection.with_colliding_directory_sources().unwrap();
    let ticket = dispatcher.submit(team).unwrap();
    dispatcher.poll().unwrap();
    assert!(dispatcher.controlled_batch_is_held(0));
    let deadline = Instant::now() + Duration::from_secs(240);
    while ticket.state() != t::TicketState::Finished {
        dispatcher.poll().unwrap();
        assert!(!matches!(
            ticket.state(),
            t::TicketState::Unknown | t::TicketState::Cancelled
        ));
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(5));
    }
    let result = read_owned(&root.join("normal-result.json")).unwrap();
    assert_eq!(result["accepted"], true);
    assert_eq!(result["directory_exec_probe"], true); // Actual exec checks all six targets, including 193.
    assert_eq!(dispatcher.occupied(), 0);
    fixture.as_mut().unwrap().allow_cleanup();
}

#[test]
fn dispatcher_partial_six_fd_transport_never_delegates_or_invokes_native() {
    for fd in [190, 191, 192, 193, 198, 199] {
        let parent = tempfile::tempdir().unwrap();
        let domain =
            t::SelectedDomain::enroll(&parent.path().join("domain"), rf("storage-domain")).unwrap();
        let mut dispatcher = t::Dispatcher::open(&domain).unwrap();
        let (mut team, mut fixture) = prepared_scoped(true);
        let root = team.workspace_root().to_path_buf();
        team.selection = team.selection.controlled_missing_resource(fd);
        let ticket = dispatcher.submit(team).unwrap();
        dispatcher.poll().unwrap();
        let deadline = Instant::now() + Duration::from_secs(15);
        while if fd == 199 {
            ticket.state() == t::TicketState::Starting
        } else {
            ticket.state() != t::TicketState::Finished
        } {
            dispatcher.poll().unwrap();
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_ne!(ticket.state(), t::TicketState::Active);
        assert_eq!(fixture.as_ref().unwrap().revision(), 0);
        assert!(!root.join("foundation-released").exists());
        assert!(!root.join("normal-invoke-a-reserve").exists());
        // Missing executable can fail before spawn; other partial transfers may
        // settle only after the actual never-latched Child wait and full history.
        if fd == 199 {
            assert_eq!(ticket.state(), t::TicketState::Unknown);
            assert_eq!(dispatcher.occupied(), 1);
        } else {
            assert_eq!(dispatcher.occupied(), 0);
        }
        drop(dispatcher);
        fixture.as_mut().unwrap().allow_cleanup();
    }
}

#[test]
fn dispatcher_actual_native_running_crashes_fill_two_fences_and_never_start_third() {
    let parent = tempfile::tempdir().unwrap();
    let domain =
        t::SelectedDomain::enroll(&parent.path().join("domain"), rf("storage-domain")).unwrap();
    let mut dispatcher = t::Dispatcher::open(&domain).unwrap();
    let (team, mut fixture) = prepared_case(true, 151);
    let root = team.workspace_root().to_path_buf();
    let ticket = dispatcher.submit(team).unwrap();
    let (second_team, mut second_fixture) = prepared_case(true, 151);
    let second_root = second_team.workspace_root().to_path_buf();
    let second = dispatcher.submit(second_team).unwrap();
    let (third_team, mut third_fixture) = prepared_scoped(true);
    let third_root = third_team.workspace_root().to_path_buf();
    let third = dispatcher.submit(third_team).unwrap();
    let deadline = Instant::now() + Duration::from_secs(125);
    while ticket.state() != t::TicketState::Unknown || second.state() != t::TicketState::Unknown {
        dispatcher.poll().unwrap();
        assert_wait_target(
            &dispatcher,
            0,
            ticket.state(),
            &root,
            root.join("dispatcher-native-running-imported").exists(),
            "actual running imports before intentional controller crash",
        );
        assert_wait_target(
            &dispatcher,
            1,
            second.state(),
            &second_root,
            second_root
                .join("dispatcher-native-running-imported")
                .exists(),
            "second actual running imports before intentional controller crash",
        );
        assert_ne!(ticket.state(), t::TicketState::Finished);
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(root.join("dispatcher-native-running-imported").exists());
    assert!(
        second_root
            .join("dispatcher-native-running-imported")
            .exists()
    );
    let history =
        inspect_native_history(&root, &fixture.as_ref().unwrap().d.f.engine.caller().domain)
            .unwrap();
    let slot = history.state.slot(&who("a")).unwrap();
    assert!(slot.facts.admission.is_some());
    assert_eq!(slot.facts.observation.as_ref().unwrap()["state"], "running");
    assert!(dispatcher.controlled_child_finalized(0));
    assert!(!dispatcher.controlled_closed_custody(0));
    assert!(dispatcher.try_settle(0).is_err());
    assert_eq!(dispatcher.occupied(), 2);
    let history = inspect_native_history(
        &second_root,
        &second_fixture.as_ref().unwrap().d.f.engine.caller().domain,
    )
    .unwrap();
    let slot = history.state.slot(&who("a")).unwrap();
    assert!(slot.facts.admission.is_some());
    assert_eq!(slot.facts.observation.as_ref().unwrap()["state"], "running");
    assert!(dispatcher.controlled_child_finalized(1));
    assert!(!dispatcher.controlled_closed_custody(1));
    dispatcher.poll().unwrap();
    assert_eq!(third.state(), t::TicketState::Pending);
    assert_eq!(third_fixture.as_ref().unwrap().revision(), 0);
    assert!(!third_root.join("foundation-released").exists());
    third.cancel();
    dispatcher.poll().unwrap();
    // This controlled crash unwinds all actual owned worker/monitor/reporter
    // destructors before the failed Child exits. It does not mint join custody.
    fixture.as_mut().unwrap().allow_cleanup();
    second_fixture.as_mut().unwrap().allow_cleanup();
    third_fixture.as_mut().unwrap().allow_cleanup();
}
