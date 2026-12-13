//! Actual K journal/source/verifier fixtures, not synthesized Slot/Facts setters.
use super::*;
use crate::coordination::native::{
    EffectBudget, LinkedSelectionMode as Mode, LinkedSelectionScope,
};

#[test]
fn actual_owned_t_plan_switch_spends_before_k_and_retains_original_owner() {
    t_transition_case(0);
}
#[test]
fn actual_owned_t_plan_switch_k_failure_keeps_pure_pending_history() {
    t_transition_case(1);
}
#[test]
fn actual_owned_t_plan_switch_confirm_failure_recovers_data_not_owner() {
    t_transition_case(2);
}
#[test]
fn actual_owned_t_plan_switch_closed_gate_refuses() {
    t_transition_case(3);
}
#[test]
fn actual_owned_t_plan_switch_wal_begin_cut_fences_live_and_cold_readers() {
    t_transition_case(4);
}
#[test]
fn actual_owned_t_plan_switch_current_source_epoch_loss_fences_confirmation() {
    t_transition_case(5);
}
#[test]
fn actual_owned_t_plan_switch_unknown_predecessor_retains_holds() {
    t_transition_case(6);
}
#[test]
fn actual_owned_t_plan_switch_expired_original_deadline_refuses() {
    t_transition_case(7);
}
#[test]
fn actual_owned_t_plan_switch_original_child_loss_refuses() {
    t_transition_case(8);
}

struct HistoricalOnlyHost;
impl CoordinationHost for HistoricalOnlyHost {
    fn authorize_read(&self, _: &str) -> crate::Result<()> {
        Ok(())
    }
    fn authorize_control(&self, _: &Request, _: &Control) -> crate::Result<()> {
        Err(crate::Error("source_epoch_lost"))
    }
    fn profile(&self, _: &ExactRef) -> crate::Result<&NativeProfile> {
        Err(crate::Error("source_epoch_lost"))
    }
    fn sources(&self, _: &Caller, _: u64, _: u64) -> crate::Result<SelectedSources<'_>> {
        Err(crate::Error("source_epoch_lost"))
    }
}
struct EpochLossPort<'a> {
    base: ControllerJournal<'a>,
    placeholder: Option<NativeCoordination>,
    calls: usize,
}
impl crate::team_controller::CoordinationPort for EpochLossPort<'_> {
    fn apply(
        &mut self,
        engine: &mut NativeCoordination,
        raw: &[u8],
        budget: &EffectBudget,
    ) -> NativeResult<MutationReport> {
        let result =
            crate::team_controller::CoordinationPort::apply(&mut self.base, engine, raw, budget)?;
        self.calls += 1;
        if self.calls == 2 {
            let mut caller =
                std::mem::replace(engine, self.placeholder.take().unwrap()).into_caller();
            caller.host.replace_inner(Box::new(HistoricalOnlyHost)); // drops/invalidate the original selected registry
            *engine = NativeCoordination::provision(caller);
        }
        Ok(result)
    }
    fn import(
        &mut self,
        engine: &mut NativeCoordination,
        header: ImportHeader,
        evidence: &VerifiedNativeEvidence,
        budget: &EffectBudget,
    ) -> NativeResult<MutationReport> {
        crate::team_controller::CoordinationPort::import(
            &mut self.base,
            engine,
            header,
            evidence,
            budget,
        )
    }
}
fn t_transition_case(failure: u8) {
    let mut f = Flow::new();
    f.linked_verifier_no_execution(true, |f, new, replacement_runtime| {
        t_transition_fixture(f, new, replacement_runtime, failure);
    });
}
fn t_transition_fixture(
    f: &mut Flow,
    new: &SelectedBatchAuthority,
    replacement_runtime: &Value,
    failure: u8,
) {
    let scope = scope(f);
    let declarations =
        f.d.f
            .pins
            .iter()
            .map(|p| DeclareSlot {
                caller: p.role.caller.clone(),
                purpose: match p.role.purpose.as_str() {
                    "contribute" => types::Purpose::Contribute,
                    "compose" => types::Purpose::Compose,
                    _ => types::Purpose::Verify,
                },
                owner_ref: p.owner_ref.clone(),
                ticket_ref: p.role.task_ref.clone(),
                ticket_revision: p.ticket_revision,
                scope_ref: p.scope_ref.clone(),
                profile_ref: p.profile_ref.clone(),
                previous_attempt_id: None,
                selection: None,
            })
            .collect::<Vec<_>>();
    let stores =
        f.d.f
            .pins
            .iter()
            .map(|pin| {
                let p =
                    f.d.f
                        .engine
                        .caller()
                        .host
                        .profile(&pin.profile_ref)
                        .unwrap();
                assert_eq!(p.data().mode, crate::native_profile::Mode::Controlled);
                p.data().store_binding_ref.clone()
            })
            .collect();
    let bases =
        f.d.f
            .pins
            .iter()
            .map(|p| p.role.source_constraints_ref.clone())
            .collect();
    let pin = &new.pins[3];
    let declaration = DeclareSlot {
        caller: pin.role.caller.clone(),
        purpose: types::Purpose::Verify,
        owner_ref: pin.owner_ref.clone(),
        ticket_ref: pin.role.task_ref.clone(),
        ticket_revision: pin.ticket_revision,
        scope_ref: pin.scope_ref.clone(),
        profile_ref: pin.profile_ref.clone(),
        previous_attempt_id: Some(scope.predecessor.attempt_id.clone()),
        selection: None,
    };
    let placeholder = NativeCoordination::provision(dummy_caller(&f.d));
    let engine = Rc::new(RefCell::new(std::mem::replace(
        &mut f.d.f.engine,
        placeholder,
    )));
    let records = store::load(engine.borrow().caller()).unwrap();
    let withdrawals = [
        "prepare-admit-a",
        "prepare-admit-b",
        "prepare-admit-c",
        "prepare-prior-d",
    ]
    .map(|key| {
        records.entries[key]
            .stage
            .receipt
            .as_ref()
            .unwrap()
            .record_ref
            .clone()
            .unwrap()
    })
    .to_vec();
    let disk = f.d.disk.clone();
    let root = f.d.f.dir.path().to_owned();
    let mut port = ControllerJournal(&disk);
    let mut epoch_loss = EpochLossPort {
        base: ControllerJournal(&disk),
        placeholder: Some(NativeCoordination::provision(dummy_caller(&f.d))),
        calls: 0,
    };
    let mut after_switch = || {
        let placeholder = NativeCoordination::provision(dummy_caller(&f.d));
        f.d.f.engine = std::mem::replace(&mut *engine.borrow_mut(), placeholder);
        f.d.f.batch = new.clone();
        f.d.f.pins = new.pins.clone();
        let path = f.d.f.dir.path().join("runtime-d.json");
        let old = read_owned(&path).unwrap();
        let mut runtime = replacement_runtime.clone();
        runtime["historical_receipts"] = json!([old["reserve_receipt"]]);
        write_owned(&path, &runtime);
        f.install();
        f.reserve("d");
        f.finalize("d");
        f.admit("d");
        let prepared = store::load(f.d.f.engine.caller()).unwrap().entries["prepare-admit-d"]
            .stage
            .receipt
            .as_ref()
            .unwrap()
            .record_ref
            .clone()
            .unwrap();
        let placeholder = NativeCoordination::provision(dummy_caller(&f.d));
        *engine.borrow_mut() = std::mem::replace(&mut f.d.f.engine, placeholder);
        prepared
    };
    crate::team_controller::exercise_linked_transition(
        &root,
        engine.clone(),
        scope,
        declarations,
        stores,
        bases,
        declaration,
        if failure == 5 {
            &mut epoch_loss
        } else {
            &mut port
        },
        failure,
        withdrawals,
        &mut after_switch,
    );
    f.d.f.engine = Rc::try_unwrap(engine).ok().unwrap().into_inner();
}

// Use the existing resolver/host over the same actual three source files. Only
// this resolver's check horizon is short; packet/manifest and native facts stay
// identical. The restored Flow host supplies the fresh A2 check explicitly.
struct ShortConsumptionSource {
    base: Box<dyn CoordinationHost>,
    source: Sources,
}
impl CoordinationHost for ShortConsumptionSource {
    fn authorize_control(&self, r: &Request, c: &Control) -> crate::Result<()> {
        self.base.authorize_control(r, c)
    }
    fn authorize_read(&self, a: &str) -> crate::Result<()> {
        self.base.authorize_read(a)
    }
    fn profile(&self, r: &ExactRef) -> crate::Result<&NativeProfile> {
        self.base.profile(r)
    }
    fn sources(&self, c: &Caller, revision: u64, now: u64) -> crate::Result<SelectedSources<'_>> {
        if *c == self.source.caller && revision == self.source.revision {
            Ok(SelectedSources {
                resolver: &self.source.resolver,
                resolved: &self.source.resolved,
                check: &self.source.check,
            })
        } else {
            self.base.sources(c, revision, now)
        }
    }
}
fn short_a1(f: &mut Flow) {
    let root = f.d.f.dir.path();
    let host = HostSelection {
        basis: rf("basis"),
        generation: rf("generation"),
        purpose: native_sources::selection::Purpose::Contribute,
        roots: roots(root, "a"),
        private_trees: ["a", "b", "c", "d"]
            .map(|n| root.join(format!("store-{n}")).to_str().unwrap().to_owned())
            .into(),
        sources: [
            ("a", Class::Rule),
            ("b", Class::AcceptedContract),
            ("c", Class::Requirement),
        ]
        .into_iter()
        .map(|(file, class)| Source {
            reference: rf(file),
            root_index: 0,
            path: file.into(),
            bytes: 1,
            class,
            audiences: vec![native_sources::selection::Purpose::Contribute],
            allowed: true,
            current: true,
            applicability: Some(Applicability {
                reference: rf(file),
                valid_from: 0,
                valid_until: 1_000_000,
            }),
        })
        .collect(),
        actions: vec![Action::ReadFile],
        role: RoleInputs::Ordinary,
        exclusions: vec![],
        applicability: vec![],
        decisions: vec![],
    };
    let resolver = SourceResolver::provision(Box::new(SourcesHost(host)), 5).unwrap();
    let plans = read_owned(&root.join("flow-plans.json")).unwrap();
    let (resolved, check) = resolver
        .resolve(&who("a"), 1, plans["a"]["question"].as_str().unwrap(), 9)
        .unwrap();
    assert_eq!(
        Some(resolved.manifest_ref()),
        f.state()
            .slot(&who("a"))
            .unwrap()
            .selection
            .as_ref()
            .map(|s| &s.source_manifest_ref)
    );
    assert_eq!(check.data()["valid_until_unix_ms"], 14);
    let placeholder = NativeCoordination::provision(dummy_caller(&f.d));
    let mut caller = std::mem::replace(&mut f.d.f.engine, placeholder).into_caller();
    caller.host.map_inner(|base| {
        Box::new(ShortConsumptionSource {
            base,
            source: Sources {
                caller: who("a"),
                revision: 1,
                resolver,
                resolved,
                check,
            },
        })
    });
    f.d.f.engine = NativeCoordination::provision(caller);
    assert_eq!(
        f.consume("a", 10, "consume-a1-short").receipt.outcome,
        Outcome::Recorded
    );
    f.install();
}

fn consumption_horizon_fixture(
    reconsume: bool,
    frozen_a1: bool,
) -> (Flow, SelectedBatchAuthority, Value) {
    let mut f = Flow::new();
    let new = f.d.f.batch.clone();
    let mut pins = new.pins.clone();
    pins[3].role.caller.attempt_id = "d-0".into();
    let mut vector = new.vector.clone();
    vector.roles = pins.iter().map(|p| p.role.clone()).collect();
    let mut batch = new.batch.clone();
    batch.authorized_batch_vector_ref = ExactRef {
        id: "prior-vector".into(),
        sha256: c_hash(c::ReportingDomain::AuthorizedVector, &vector).unwrap(),
    };
    let prior = SelectedBatchAuthority::provision(
        batch.clone(),
        vector,
        ExactRef {
            id: "prior-batch".into(),
            sha256: c_hash(c::ReportingDomain::Batch, &batch).unwrap(),
        },
        pins.clone(),
        &Approval,
    )
    .unwrap();
    let placeholder = NativeCoordination::provision(dummy_caller(&f.d));
    let mut caller = std::mem::replace(&mut f.d.f.engine, placeholder).into_caller();
    caller.batches = vec![prior.clone(), new.clone()];
    f.d.f.engine = NativeCoordination::provision(caller);
    let mut catalog = f.d.disk.catalog().unwrap();
    catalog["batches"] = json!([&prior, &new].iter().map(|b| json!({"batch":b.batch,"vector":b.vector,"batch_ref":b.batch_ref,
        "pins":b.pins.iter().map(|p| json!({"owner_ref":p.owner_ref,"ticket_revision":p.ticket_revision,"scope_ref":p.scope_ref,"profile_ref":p.profile_ref})).collect::<Vec<_>>()})).collect::<Vec<_>>());
    write_owned(&f.d.disk.directory.join("catalog.json"), &catalog);
    let mut owned = f.d.disk.evidence().unwrap();
    owned["catalog_sha256"] = json!(codec::bytes_hash(&encode(&catalog).unwrap()));
    f.d.disk.save(&owned);
    let runtime_path = f.d.f.dir.path().join("runtime-d.json");
    let replacement_runtime = read_owned(&runtime_path).unwrap();
    let mut old = replacement_runtime.clone();
    old["reserve_request"]["caller"] = json!(pins[3].role.caller);
    old["reserve_request"]["request_id"] = json!("reserve-d-0");
    old["reserve_receipt"] = json!({"contract":codec::CONTRACT,"operation":"reserve","caller":pins[3].role.caller,"request_id":"reserve-d-0",
        "request_sha256":codec::structured_hash("reserve", &old["reserve_request"]).unwrap(),"authority_revision":1,"outcome":"rejected","reason":"controlled capacity refusal",
        "facts":{"execution_authorized":false,"execution_id":null,"reservation_ref":null}});
    old["observation"] = Value::Null;
    write_owned(&runtime_path, &old);
    f.d.f.batch = prior;
    f.d.f.pins = pins;
    f.install();
    f.d.initialize();
    let pin = &f.d.f.pins[3];
    let declaration = req(
        "declare-prior-d",
        f.revision(),
        10,
        Control::DeclareSlot(Box::new(DeclareSlot {
            caller: pin.role.caller.clone(),
            purpose: types::Purpose::Verify,
            owner_ref: pin.owner_ref.clone(),
            ticket_ref: pin.role.task_ref.clone(),
            ticket_revision: pin.ticket_revision,
            scope_ref: pin.scope_ref.clone(),
            profile_ref: pin.profile_ref.clone(),
            previous_attempt_id: None,
            selection: None,
        })),
    );
    assert_eq!(f.d.apply(&declaration).receipt.outcome, Outcome::Recorded);
    for name in ["c", "a", "b"] {
        f.declare(name);
    }
    f.reserve("c");
    f.reserve("a");
    f.admit("a");
    short_a1(&mut f);
    if reconsume && !frozen_a1 {
        assert_eq!(
            f.consume("a", 10, "consume-a2-fresh").receipt.outcome,
            Outcome::Recorded
        );
    }
    f.reserve("b");
    f.admit("b");
    assert_eq!(
        f.consume("b", 10, "consume-b").receipt.outcome,
        Outcome::Recorded
    );
    f.finalize("c");
    f.admit("c");
    if reconsume && frozen_a1 {
        assert_eq!(
            f.consume("a", 10, "consume-a2-fresh").receipt.outcome,
            Outcome::Recorded
        );
    }
    // Real rejected-Reserve evidence is prepared/verified/imported only AFTER
    // the three actual producer admissions, not seeded into reducer Facts.
    let digest = codec::structured_hash("reserve", &old["reserve_request"]).unwrap();
    assert_eq!(
        f.apply(
            "prepare-prior-d",
            Control::PrepareEffect(PrepareEffect {
                caller: f.d.f.pins[3].role.caller.clone(),
                assignment_revision: 1,
                operation: PilotOperation::Reserve,
                request_ref: ExactRef {
                    id: "reserve-d-0".into(),
                    sha256: digest.clone()
                },
                request_sha256: digest
            }),
            10
        )
        .receipt
        .outcome,
        Outcome::Recorded
    );
    let evidence = NativeVerifier
        .verify(
            f.d.f
                .engine
                .caller()
                .host
                .profile(&f.d.f.pins[3].profile_ref)
                .unwrap(),
            ProofSelector::decode(
                &encode(&json!({"kind":"receipt","request":old["reserve_request"]})).unwrap(),
            )
            .unwrap(),
            10,
        )
        .unwrap();
    let header = ImportHeader {
        contract: CONTRACT.into(),
        authority_id: "authority".into(),
        request_id: "prior-verifier-no-execution".into(),
        expected_revision: f.revision(),
        at_unix_ms: 10,
        caller: f.d.f.pins[3].role.caller.clone(),
        assignment_revision: 1,
        source_manifest_ref: None,
        profile_ref: f.d.f.pins[3].profile_ref.clone(),
    };
    assert_eq!(
        import(&mut f.d, header, &evidence, &storage::SystemEvidenceIo)
            .unwrap()
            .receipt
            .outcome,
        Outcome::Recorded
    );
    drop(evidence);
    (f, new, replacement_runtime)
}

#[test]
fn actual_consumption_horizon_a2_supersedes_expired_a1_under_original_active_t_owner() {
    let (mut f, new, runtime) = consumption_horizon_fixture(true, false);
    let before = f.state();
    let a1 = before
        .consumptions
        .iter()
        .find(|(_, r, _)| r.payload.caller == who("a"))
        .unwrap()
        .clone();
    let a2 = before
        .consumptions
        .iter()
        .rev()
        .find(|(_, r, _)| r.payload.caller == who("a"))
        .unwrap()
        .clone();
    assert_eq!(a1.1.valid_until_unix_ms, 14);
    assert_eq!(a2.1.valid_until_unix_ms, 240010);
    assert_eq!(
        before
            .consumed_vector
            .as_ref()
            .unwrap()
            .contributions
            .iter()
            .find(|c| c.caller == who("a"))
            .unwrap()
            .consumption_ref,
        a2.0
    );
    assert_ne!(a1.2, a2.2);
    let proof =
        f.d.f
            .engine
            .controller_linked_selection(scope(&f), Mode::Predecessor, 20, &budget())
            .unwrap();
    assert!(proof.predecessor_no_execution());
    proof.check(20, &budget()).unwrap();
    t_transition_fixture(&mut f, &new, &runtime, 9);
    let after = f.state();
    assert!(after.consumptions.contains(&a1));
    assert!(after.consumptions.contains(&a2));
    assert_eq!(
        after
            .contributions
            .iter()
            .find(|c| c.caller == who("a"))
            .unwrap()
            .consumption_ref,
        a2.0
    );
    assert_eq!(
        after.slot(&who("a")).unwrap().check.as_ref(),
        Some(&a2.2[0])
    );
}
#[test]
fn actual_consumption_horizon_expired_current_a1_still_denies_active_t_rework() {
    let (mut f, new, runtime) = consumption_horizon_fixture(false, false);
    let before = f.state().consumptions;
    assert_eq!(
        f.d.f
            .engine
            .controller_linked_selection(scope(&f), Mode::Predecessor, 20, &budget())
            .err()
            .unwrap()
            .reason,
        Reason::ReviewBlocked
    );
    t_transition_fixture(&mut f, &new, &runtime, 10);
    assert_eq!(f.state().consumptions, before);
}
#[test]
fn actual_consumption_horizon_frozen_a1_cannot_be_relabelled_as_current_a2() {
    let (f, _, _) = consumption_horizon_fixture(true, true);
    let state = f.state();
    let composer = state.slot(&who("c")).unwrap();
    assert_eq!(
        state.dependencies(
            composer.declaration.purpose,
            &who("c"),
            composer.revision,
            composer.selection.as_ref().unwrap()
        ),
        Err(Reason::DependencyBlocked)
    );
    assert_eq!(
        f.d.f
            .engine
            .controller_linked_selection(scope(&f), Mode::Predecessor, 20, &budget())
            .err()
            .unwrap()
            .reason,
        Reason::DependencyBlocked
    );
}

fn budget() -> EffectBudget {
    EffectBudget::new(
        std::time::Instant::now() + Duration::from_secs(3),
        Arc::new(AtomicBool::new(false)),
    )
    .unwrap()
}
fn scope(f: &Flow) -> LinkedSelectionScope {
    let caller = f.d.f.engine.caller();
    let old = caller
        .batches
        .iter()
        .find(|b| b.batch_ref.id == "prior-batch")
        .unwrap();
    let new = caller
        .batches
        .iter()
        .find(|b| b.batch_ref != old.batch_ref)
        .unwrap();
    LinkedSelectionScope {
        old_batch_ref: old.batch_ref.clone(),
        old_vector_ref: old.batch.authorized_batch_vector_ref.clone(),
        new_batch_ref: new.batch_ref.clone(),
        new_vector_ref: new.batch.authorized_batch_vector_ref.clone(),
        predecessor: old.pins[3].role.caller.clone(),
        replacement: new.pins[3].role.caller.clone(),
        unaffected: old.pins[..3].to_vec(),
    }
}

fn historical_read_fixture() -> (DurableFixture, LinkedSelectionScope) {
    let mut f = Flow::new();
    f.prior_verifier_no_execution();
    let selected = scope(&f);
    f.declare("d");
    (f.d, selected)
}
struct AfterInventory {
    base: Box<dyn InventoryHost>,
    action: RefCell<Option<Box<dyn FnOnce()>>>,
    witnessed: Rc<Cell<bool>>,
}
impl InventoryHost for AfterInventory {
    fn validate_settlement(
        &self,
        r: &InventoryRequirement<'_>,
        a: BudgetInventory,
    ) -> crate::Result<Vec<u64>> {
        let unsettled = self.base.validate_settlement(r, a)?;
        assert!(unsettled.is_empty());
        if let Some(action) = self.action.borrow_mut().take() {
            self.witnessed.set(true);
            action();
        }
        Ok(unsettled)
    }
    fn validate(
        &self,
        r: &InventoryRequirement<'_>,
        a: BudgetInventory,
    ) -> crate::Result<Vec<u64>> {
        let unsettled = self.base.validate(r, a)?;
        assert!(
            unsettled.is_empty(),
            "must reach a fully validated independent inventory callback"
        );
        if let Some(action) = self.action.borrow_mut().take() {
            self.witnessed.set(true);
            action();
        }
        Ok(unsettled) // Deliberately apparently-valid accounting AFTER mutation.
    }
}
fn after_inventory(d: &mut DurableFixture, action: impl FnOnce() + 'static) -> Rc<Cell<bool>> {
    let placeholder = NativeCoordination::provision(dummy_caller(d));
    let mut caller = std::mem::replace(&mut d.f.engine, placeholder).into_caller();
    let witnessed = Rc::new(Cell::new(false));
    caller.inventory.map_inner(|base| {
        Box::new(AfterInventory {
            base,
            action: RefCell::new(Some(Box::new(action))),
            witnessed: witnessed.clone(),
        })
    });
    d.f.engine = NativeCoordination::provision(caller);
    witnessed
}
#[test]
fn dispatcher_native_settlement_rejects_inventory_callback_drift_after_proof() {
    let mut d = DurableFixture::new(false);
    d.initialize();
    let proof = {
        let guard = WorkspaceGuard::existing(d.f.dir.path(), Duration::ZERO).unwrap();
        d.f.engine
            .closed_scope_settlement(&[], &[], &guard, &budget())
            .unwrap()
    };
    let root = d.f.dir.path().to_path_buf();
    let witnessed = after_inventory(&mut d, move || {
        fs::write(
            root.join("state/coordination-native-v1/.dispatcher-drift.tmp"),
            b"changed after inventory validation",
        )
        .unwrap();
    });
    let guard = WorkspaceGuard::existing(d.f.dir.path(), Duration::ZERO).unwrap();
    d.f.engine
        .validate_closed_scope_settlement(&proof, &guard, &budget())
        .unwrap();
    assert!(
        !witnessed.get(),
        "final equality checks must not invoke inventory callbacks"
    );
    assert!(
        d.f.engine
            .closed_scope_settlement(&[], &[], &guard, &budget())
            .is_err()
    );
    assert!(
        witnessed.get(),
        "must reach the actual independent inventory callback"
    );
}

#[test]
fn retained_native_settlement_and_read_observation_cannot_survive_selected_owner_drop() {
    let mut d = DurableFixture::new(false);
    d.initialize();
    let root = d.f.dir.path().to_owned();
    let guard = WorkspaceGuard::existing(&root, Duration::ZERO).unwrap();
    let proof =
        d.f.engine
            .closed_scope_settlement(&[], &[], &guard, &budget())
            .unwrap();
    proof.check_domain().unwrap();
    drop(d.f.selected_domain);
    assert_eq!(
        proof.check_domain().unwrap_err().code(),
        "scope_guard_retired"
    );
    assert_eq!(
        d.f.engine
            .validate_closed_scope_settlement(&proof, &guard, &budget())
            .unwrap_err()
            .reason,
        Reason::Unauthorized
    );
    assert_eq!(
        d.f.engine
            .closed_scope_settlement(&[], &[], &guard, &budget())
            .err()
            .unwrap()
            .reason,
        Reason::Unauthorized
    );
}
#[test]
fn dispatcher_native_settlement_rejects_stale_history_and_uncovered_callers() {
    let mut f = Flow::new();
    f.d.initialize();
    let proof = {
        let guard = WorkspaceGuard::existing(f.d.f.dir.path(), Duration::ZERO).unwrap();
        f.d.f
            .engine
            .closed_scope_settlement(&[who("a")], &[], &guard, &budget())
            .unwrap()
    };
    f.declare("a");
    let guard = WorkspaceGuard::existing(f.d.f.dir.path(), Duration::ZERO).unwrap();
    assert!(
        f.d.f
            .engine
            .validate_closed_scope_settlement(&proof, &guard, &budget())
            .is_err()
    );
    assert!(
        f.d.f
            .engine
            .closed_scope_settlement(&[], &[], &guard, &budget())
            .is_err()
    );
    f.d.f
        .engine
        .closed_scope_settlement(&[who("a")], &[], &guard, &budget())
        .unwrap();
}
#[test]
fn dispatcher_native_settlement_rejects_read_authority_retired_by_inventory_callback() {
    let mut d = DurableFixture::new(false);
    d.initialize();
    let authorized = d.f.authorized.clone();
    let witnessed = after_inventory(&mut d, move || authorized.set(false));
    let guard = WorkspaceGuard::existing(d.f.dir.path(), Duration::ZERO).unwrap();
    assert!(
        d.f.engine
            .closed_scope_settlement(&[], &[], &guard, &budget())
            .is_err()
    );
    assert!(witnessed.get());
}
struct HistoricalReadProbe(Rc<Cell<usize>>);
impl CoordinationHost for HistoricalReadProbe {
    fn authorize_read(&self, _: &str) -> crate::Result<()> {
        self.0.set(self.0.get() + 1);
        Ok(())
    }
    fn authorize_control(&self, _: &Request, _: &Control) -> crate::Result<()> {
        Err(crate::Error("historical_control_callback_forbidden"))
    }
    fn profile(&self, _: &ExactRef) -> crate::Result<&NativeProfile> {
        Err(crate::Error("historical_profile_callback_forbidden"))
    }
    fn sources(&self, _: &Caller, _: u64, _: u64) -> crate::Result<SelectedSources<'_>> {
        Err(crate::Error("historical_source_callback_forbidden"))
    }
}

#[test]
fn historical_observation_reuses_one_replay_with_full_reread_and_inert_links() {
    use std::os::unix::fs::MetadataExt;
    for inert_links in [false, true] {
        let (mut d, selected) = historical_read_fixture();
        if inert_links {
            let request = req(
                "historical-inert-links",
                d.disk.evidence().unwrap()["frames"]
                    .as_array()
                    .unwrap()
                    .len() as u64,
                10,
                Control::MarkUnknown(MarkUnknown {
                    caller: selected.replacement.clone(),
                    assignment_revision: 2,
                    reason: UnknownReason::NativeUnknown,
                }),
            );
            let result = d
                .apply_with(
                    &request,
                    &Fault {
                        stage: 255,
                        cleanup_fail: true,
                        create_count: Cell::new(0),
                    },
                )
                .unwrap();
            assert_eq!(result.durability, Durability::Committed);
            assert_eq!(result.receipt.outcome, Outcome::Recorded);
            let evidence = d.disk.evidence().unwrap();
            assert_eq!(evidence["temps"].as_array().unwrap().len(), 2);
            let last = evidence["frames"].as_array().unwrap().last().unwrap();
            assert_eq!(
                fs::metadata(
                    d.f.dir
                        .path()
                        .join(last["leaf"]["relative"].as_str().unwrap())
                )
                .unwrap()
                .nlink(),
                2
            );
        }
        let reads = Rc::new(Cell::new(0));
        let placeholder = NativeCoordination::provision(dummy_caller(&d));
        let mut caller = std::mem::replace(&mut d.f.engine, placeholder).into_caller();
        caller
            .host
            .replace_inner(Box::new(HistoricalReadProbe(reads.clone())));
        d.f.engine = NativeCoordination::provision(caller);
        let witnessed = after_inventory(&mut d, || {});
        let frames = d.disk.evidence().unwrap()["frames"]
            .as_array()
            .unwrap()
            .len();
        let before = snapshot(d.f.dir.path());
        let usage = d.f.usage();
        store::read_trace::reset();
        let proof =
            d.f.engine
                .controller_linked_selection(selected, Mode::Historical, 0, &budget())
                .unwrap();
        let counts = store::read_trace::counts();
        assert!(proof.selection_records().unwrap().is_some());
        assert!(witnessed.get());
        assert_eq!(
            reads.get(),
            1,
            "authorization retained; replay must not invoke control/profile/source callbacks"
        );
        assert_eq!(counts.observations, 2);
        assert_eq!(counts.frame_reads, 2 * frames);
        assert_eq!(counts.loader_replays, 1);
        assert_eq!(counts.decoded_frames, frames);
        assert_eq!(snapshot(d.f.dir.path()), before);
        assert_eq!(d.f.usage(), usage);
    }
}

#[test]
fn historical_observation_refuses_post_inventory_bytes_and_namespace_changes() {
    for attack in [
        "early_stage",
        "early_confirm",
        "malformed",
        "gap",
        "truncate",
        "absent",
        "raw_name",
        "raw_type",
        "temp",
    ] {
        let (mut d, selected) = historical_read_fixture();
        let directory = d.f.dir.path().join("state/coordination-native-v1");
        let frames = d.disk.evidence().unwrap()["frames"]
            .as_array()
            .unwrap()
            .len();
        let witnessed = after_inventory(&mut d, move || match attack {
            "early_stage" | "early_confirm" => {
                let name = if attack == "early_stage" {
                    "000001.json"
                } else {
                    "000002.json"
                };
                let path = directory.join(name);
                let mut raw = fs::read(&path).unwrap();
                raw[0] ^= 1;
                fs::write(path, raw).unwrap();
            }
            "malformed" => {
                fs::write(directory.join("000001.json"), b"malformed observed frame").unwrap();
            }
            "gap" => {
                fs::remove_file(directory.join("000002.json")).unwrap();
            }
            "truncate" => {
                fs::remove_file(directory.join(format!("{frames:06}.json"))).unwrap();
            }
            "absent" => {
                fs::rename(&directory, directory.with_extension("retained")).unwrap();
            }
            "raw_name" => fs::create_dir(directory.join("raw-post-callback")).unwrap(),
            "raw_type" => {
                fs::write(directory.join("raw-post-callback"), b"not a directory").unwrap()
            }
            _ => fs::write(
                directory.join(".handoff-post-callback.tmp"),
                b"inert occupancy",
            )
            .unwrap(),
        });
        store::read_trace::reset();
        let error =
            d.f.engine
                .controller_linked_selection(selected, Mode::Historical, 0, &budget())
                .err()
                .unwrap();
        assert!(
            witnessed.get(),
            "must mutate AFTER apparently valid inventory: {attack}"
        );
        assert_eq!(
            error.reason,
            if matches!(attack, "gap" | "raw_type") {
                Reason::AuthorityCorrupt
            } else {
                Reason::StorageUncertain
            },
            "{attack}"
        );
        let counts = store::read_trace::counts();
        assert_eq!(counts.observations, 2, "{attack}");
        assert_eq!(
            counts.loader_replays, 1,
            "changed bytes must never be reinterpreted/adopted: {attack}"
        );
        assert_eq!(counts.decoded_frames, frames, "{attack}");
        if matches!(
            attack,
            "early_stage" | "early_confirm" | "malformed" | "raw_name" | "temp"
        ) {
            assert_eq!(
                counts.frame_reads,
                frames * 2,
                "still read ALL safe fresh frames after mismatch: {attack}"
            );
        }
    }
}

#[test]
fn historical_observation_refuses_valid_append_without_adopting_tail() {
    let (mut d, selected) = historical_read_fixture();
    let baseline = d.disk.evidence().unwrap();
    let frames = baseline["frames"].as_array().unwrap().len();
    let request = req(
        "actual-append-observation",
        frames as u64,
        10,
        Control::MarkUnknown(MarkUnknown {
            caller: selected.replacement.clone(),
            assignment_revision: 2,
            reason: UnknownReason::NativeUnknown,
        }),
    );
    assert_eq!(d.apply(&request).receipt.outcome, Outcome::Recorded);
    let directory = d.f.dir.path().join("state/coordination-native-v1");
    let tail: Vec<_> = (frames + 1..=frames + 2)
        .map(|revision| {
            let path = directory.join(format!("{revision:06}.json"));
            let raw = fs::read(&path).unwrap();
            fs::remove_file(&path).unwrap();
            (path, raw)
        })
        .collect();
    // Restore an honestly owned baseline and fresh budget BEFORE the read call;
    // append the actual publisher's valid frames only inside its inventory callback.
    d.disk.save(&baseline);
    let mut d = d.reopen();
    let witnessed = after_inventory(&mut d, move || {
        for (path, raw) in tail {
            fs::write(path, raw).unwrap();
        }
    });
    store::read_trace::reset();
    let error =
        d.f.engine
            .controller_linked_selection(selected, Mode::Historical, 0, &budget())
            .err()
            .unwrap();
    assert!(witnessed.get());
    assert_eq!(error.reason, Reason::StorageUncertain);
    let counts = store::read_trace::counts();
    assert_eq!(counts.observations, 2);
    assert_eq!(counts.frame_reads, 2 * frames + 2);
    assert_eq!(counts.loader_replays, 1);
    assert_eq!(counts.decoded_frames, frames);
}

#[test]
fn historical_observation_final_read_expiry_keeps_original_unit() {
    let (d, selected) = historical_read_fixture();
    let frames = d.disk.evidence().unwrap()["frames"]
        .as_array()
        .unwrap()
        .len() as u64;
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    let unit = EffectBudget::new(deadline, Arc::new(AtomicBool::new(false))).unwrap();
    let reached = Rc::new(Cell::new(false));
    let observed = reached.clone();
    store::read_trace::reset();
    let _hook = store::read_trace::scope(move |observation, revision| {
        if observation == 2 && revision == frames {
            let remaining = deadline.saturating_duration_since(std::time::Instant::now());
            assert!(
                !remaining.is_zero(),
                "must reach the LAST actual reread inside the original unit"
            );
            observed.set(true);
            std::thread::sleep(remaining + Duration::from_millis(25));
        }
    });
    let error =
        d.f.engine
            .controller_linked_selection(selected, Mode::Historical, 0, &unit)
            .err()
            .unwrap();
    assert!(reached.get());
    assert!(unit.check().is_err());
    assert_eq!(error.reason, Reason::StorageUncertain);
    let counts = store::read_trace::counts();
    assert_eq!(counts.observations, 2);
    assert_eq!(counts.frame_reads, 2 * frames as usize);
    assert_eq!(counts.loader_replays, 1);
}

#[test]
fn live_linked_modes_keep_two_full_loader_replays() {
    let verify = |f: &Flow, mode: Mode| {
        let selected = scope(f);
        let state = f.state();
        assert_eq!(
            state.batch.as_ref().unwrap().batch_ref,
            if mode == Mode::Predecessor {
                selected.old_batch_ref.clone()
            } else {
                selected.new_batch_ref.clone()
            },
            "proof must run at its actual old/new batch lifecycle boundary"
        );
        assert!(
            state
                .slot(&selected.predecessor)
                .unwrap()
                .proven_no_execution()
        );
        let frames = f.revision() as usize;
        store::read_trace::reset();
        let proof =
            f.d.f
                .engine
                .controller_linked_selection(selected, mode, 10, &budget())
                .unwrap();
        assert_eq!(
            proof.selection_records().unwrap().is_some(),
            mode == Mode::Current
        );
        let counts = store::read_trace::counts();
        assert_eq!(counts.observations, 2);
        assert_eq!(counts.frame_reads, 2 * frames);
        assert_eq!(counts.loader_replays, 2);
        assert_eq!(counts.decoded_frames, 2 * frames);
    };
    let mut f = Flow::new();
    let mut predecessor_checked = false;
    f.linked_verifier_no_execution(false, |f, _, _| {
        assert!(!predecessor_checked);
        verify(f, Mode::Predecessor); // Before the helper's durable bind-final.
        predecessor_checked = true;
    });
    assert!(
        predecessor_checked,
        "must reach the actual before-bind callback"
    );
    f.declare("d");
    verify(&f, Mode::Current);
}

#[test]
fn read_observation_preserves_absence_temp_occupancy_and_pending_accounting() {
    let f = Fixture::new();
    let guard = WorkspaceGuard::existing(f.dir.path(), Duration::ZERO).unwrap();
    let unit = budget();
    let directory = f.dir.path().join("state/coordination-native-v1");
    assert!(!directory.exists());
    let (history, missing) = store::load_observed(f.engine.caller(), &unit).unwrap();
    assert_eq!(history.frames, 0);
    assert!(history.pending.is_none());
    fs::create_dir(&directory).unwrap();
    assert!(
        !store::reread_matches(f.engine.caller(), &missing, &unit).unwrap(),
        "absent is not present-and-empty"
    );
    let temp = directory.join(".handoff-occupancy.tmp");
    fs::write(&temp, b"abc").unwrap();
    let (history, observation) = store::load_observed(f.engine.caller(), &unit).unwrap();
    assert_eq!(history.temps, 1);
    assert_eq!(history.temp_bytes, 3);
    assert!(store::reread_matches(f.engine.caller(), &observation, &unit).unwrap());
    fs::write(&temp, b"abcd").unwrap();
    assert!(!store::reread_matches(f.engine.caller(), &observation, &unit).unwrap());
    fs::remove_file(&temp).unwrap();
    assert!(!store::reread_matches(f.engine.caller(), &observation, &unit).unwrap());
    drop(guard);

    let mut d = DurableFixture::new(false);
    let request = d.f.bind("pending-observed", 0, 10);
    assert_eq!(
        d.apply_with(
            &request,
            &SyncFault {
                at: 3,
                count: Cell::new(0)
            }
        )
        .unwrap()
        .durability,
        Durability::DurabilityUncertain
    );
    let guard = WorkspaceGuard::existing(d.f.dir.path(), Duration::ZERO).unwrap();
    let unit = budget();
    let (history, observation) = store::load_observed(d.f.engine.caller(), &unit).unwrap();
    assert_eq!(history.frames, 1);
    assert_eq!(
        history.pending.as_deref(),
        Some(request.request_id.as_str())
    );
    assert_eq!(history.holds_bytes, 8 * MIB);
    assert_eq!(history.holds_frames, 16);
    assert_eq!(
        store::inventory(d.f.engine.caller(), &guard, &history).unwrap(),
        vec![1]
    );
    assert!(store::reread_matches(d.f.engine.caller(), &observation, &unit).unwrap());
}

#[test]
fn linked_history_requires_actual_bind_declaration_and_preserves_later_history_without_permission()
{
    let mut f = Flow::new();
    f.prior_verifier_no_execution();
    let selected = scope(&f);
    assert!(
        f.d.f
            .engine
            .controller_linked_selection(selected.clone(), Mode::Historical, 0, &budget())
            .is_err(),
        "missing replacement declaration"
    );
    let mut wrong_predecessor = f.d.f.declare("d", f.revision(), 10);
    if let Control::DeclareSlot(p) = &mut wrong_predecessor.control {
        p.previous_attempt_id = Some("not-the-predecessor".into());
    }
    assert_eq!(
        f.d.apply(&wrong_predecessor).receipt.outcome,
        Outcome::Rejected
    );
    let mut correct = f.d.f.declare("d", f.revision(), 10);
    correct.request_id = "declare-d-linked".into();
    if let Control::DeclareSlot(p) = &mut correct.control {
        p.previous_attempt_id = Some("d-0".into());
    }
    assert_eq!(f.d.apply(&correct).receipt.outcome, Outcome::Recorded);
    let proof =
        f.d.f
            .engine
            .controller_linked_selection(selected.clone(), Mode::Historical, 0, &budget())
            .unwrap();
    let history = store::load(f.d.f.engine.caller()).unwrap();
    let (bind, declaration, revision) = proof.selection_records().unwrap().unwrap();
    assert_eq!(
        Some(bind),
        history.entries["bind-final"]
            .stage
            .receipt
            .as_ref()
            .unwrap()
            .record_ref
            .as_ref()
    );
    assert_eq!(
        Some(declaration),
        history.entries["declare-d-linked"]
            .stage
            .receipt
            .as_ref()
            .unwrap()
            .record_ref
            .as_ref()
    );
    assert_eq!(proof.predecessor_revision(), 1);
    assert_eq!(revision, 2);
    for key in [
        "bind-final",
        "declare-d-linked",
        "prior-verifier-no-execution",
    ] {
        assert!(
            proof.record_refs().contains(
                history.entries[key]
                    .stage
                    .receipt
                    .as_ref()
                    .unwrap()
                    .record_ref
                    .as_ref()
                    .unwrap()
            )
        );
    }
    let guard = WorkspaceGuard::existing(f.d.f.dir.path(), Duration::ZERO).unwrap();
    assert!(
        proof
            .validate_with_guard(&f.d.f.engine, &guard, 10, &budget())
            .is_err(),
        "historical DATA cannot become live metadata"
    );
    drop(guard);
    f.declare("a");
    let guard = WorkspaceGuard::existing(f.d.f.dir.path(), Duration::ZERO).unwrap();
    proof
        .validate_history_with_guard(&f.d.f.engine, &guard, &budget())
        .unwrap();
    drop(guard);
    for mutation in 0..4 {
        let mut wrong = selected.clone();
        match mutation {
            0 => wrong.old_batch_ref = rf("foreign-previous"),
            1 => wrong.new_vector_ref = rf("wrong-vector"),
            2 => wrong.predecessor.run_id = "foreign-run".into(),
            _ => wrong.unaffected[0].scope_ref = rf("changed-sibling-scope"),
        }
        assert!(
            f.d.f
                .engine
                .controller_linked_selection(wrong, Mode::Historical, 0, &budget())
                .is_err()
        );
    }
}

#[test]
fn retained_genuine_history_source_cannot_feed_journal_after_domain_retirement() {
    let mut f = Flow::new();
    f.prior_verifier_no_execution();
    let selected = scope(&f);
    let mut declaration = f.d.f.declare("d", f.revision(), 10);
    declaration.request_id = "retained-linked-declaration".into();
    if let Control::DeclareSlot(p) = &mut declaration.control {
        p.previous_attempt_id = Some("d-0".into());
    }
    assert_eq!(f.d.apply(&declaration).receipt.outcome, Outcome::Recorded);
    let proof =
        f.d.f
            .engine
            .controller_linked_selection(selected, Mode::Historical, 0, &budget())
            .unwrap();
    assert!(proof.selection_records().unwrap().is_some());
    let root = f.d.f.dir.path().to_owned();
    let owner = f.d.f.selected_domain;
    let error = crate::team_controller::controlled_retired_history_consumer(
        &root,
        proof,
        Box::new(move || drop(owner)),
    )
    .unwrap_err();
    assert_eq!(error.code(), "scope_guard_retired");
}

#[test]
fn linked_predecessor_after_three_producer_admissions_and_live_tip_source_epoch_fences() {
    let mut f = Flow::new();
    let mut predecessor = None;
    f.linked_verifier_no_execution(true, |f, _, _| {
        let state = f.state();
        assert_eq!(
            state
                .slots
                .values()
                .filter(|s| s.facts.admission.is_some())
                .count(),
            3
        );
        assert!(
            state
                .slot(&scope(f).predecessor)
                .unwrap()
                .proven_no_execution()
        );
        predecessor = Some(
            f.d.f
                .engine
                .controller_linked_selection(scope(f), Mode::Predecessor, 10, &budget())
                .unwrap(),
        );
        let guard = WorkspaceGuard::existing(f.d.f.dir.path(), Duration::ZERO).unwrap();
        predecessor
            .as_ref()
            .unwrap()
            .validate_with_guard(&f.d.f.engine, &guard, 10, &budget())
            .unwrap();
        assert!(
            predecessor
                .as_ref()
                .unwrap()
                .selection_records()
                .unwrap()
                .is_none()
        );
    });
    f.declare("d");
    let proof =
        f.d.f
            .engine
            .controller_linked_selection(scope(&f), Mode::Current, 10, &budget())
            .unwrap();
    let guard = WorkspaceGuard::existing(f.d.f.dir.path(), Duration::ZERO).unwrap();
    assert!(
        predecessor
            .unwrap()
            .validate_with_guard(&f.d.f.engine, &guard, 10, &budget())
            .is_err()
    );
    proof
        .validate_with_guard(&f.d.f.engine, &guard, 10, &budget())
        .unwrap();
    drop(guard);
    // Same K tip, but changing a selected local source must not remain live.
    let source = f.d.f.dir.path().join("a/a");
    let original = fs::read(&source).unwrap();
    fs::write(&source, b"changed").unwrap();
    let guard = WorkspaceGuard::existing(f.d.f.dir.path(), Duration::ZERO).unwrap();
    assert!(
        proof
            .validate_with_guard(&f.d.f.engine, &guard, 10, &budget())
            .is_err()
    );
    proof
        .validate_history_with_guard(&f.d.f.engine, &guard, &budget())
        .unwrap();
    drop(guard);
    fs::write(&source, original).unwrap();
    // Replacing the actual host invalidates its retained private generation.
    f.install();
    let guard = WorkspaceGuard::existing(f.d.f.dir.path(), Duration::ZERO).unwrap();
    assert!(
        proof
            .validate_with_guard(&f.d.f.engine, &guard, 10, &budget())
            .is_err()
    );
    proof
        .validate_history_with_guard(&f.d.f.engine, &guard, &budget())
        .unwrap();
}

#[test]
fn linked_unknown_and_pending_declarations_are_not_confirmed_lineage() {
    let mut f = Flow::new();
    f.prior_verifier_no_execution();
    let old = scope(&f).predecessor;
    let report = f.apply(
        "old-unknown",
        Control::MarkUnknown(MarkUnknown {
            caller: old,
            assignment_revision: 1,
            reason: UnknownReason::NativeUnknown,
        }),
        10,
    );
    assert_eq!(report.receipt.outcome, Outcome::Recorded);
    let mut declaration = f.d.f.declare("d", f.revision(), 10);
    if let Control::DeclareSlot(p) = &mut declaration.control {
        p.previous_attempt_id = Some("d-0".into());
    }
    assert_eq!(f.d.apply(&declaration).receipt.outcome, Outcome::Rejected);
    assert!(
        f.d.f
            .engine
            .controller_linked_selection(scope(&f), Mode::Historical, 0, &budget())
            .is_err()
    );

    let mut f = Flow::new();
    f.prior_verifier_no_execution();
    let mut declaration = f.d.f.declare("d", f.revision(), 10);
    if let Control::DeclareSlot(p) = &mut declaration.control {
        p.previous_attempt_id = Some("d-0".into());
    }
    let report =
        f.d.apply_with(
            &declaration,
            &SyncFault {
                at: 3,
                count: Cell::new(0),
            },
        )
        .unwrap();
    assert_ne!(report.durability, Durability::Committed);
    assert!(
        f.d.f
            .engine
            .controller_linked_selection(scope(&f), Mode::Historical, 0, &budget())
            .is_err()
    );
}

#[test]
fn linked_live_metadata_is_default_unsupported_and_foreign_guard_or_advanced_tip_refuses() {
    struct ReadOnlyHost;
    impl CoordinationHost for ReadOnlyHost {
        fn authorize_control(&self, _: &Request, _: &Control) -> crate::Result<()> {
            Err(crate::Error("read_only"))
        }
        fn authorize_read(&self, _: &str) -> crate::Result<()> {
            Ok(())
        }
        fn profile(&self, _: &ExactRef) -> crate::Result<&NativeProfile> {
            Err(crate::Error("unselected"))
        }
        fn sources(&self, _: &Caller, _: u64, _: u64) -> crate::Result<SelectedSources<'_>> {
            Err(crate::Error("unselected"))
        }
    }
    let mut f = Flow::new();
    f.prior_verifier_no_execution();
    f.declare("d");
    let proof =
        f.d.f
            .engine
            .controller_linked_selection(scope(&f), Mode::Current, 10, &budget())
            .unwrap();
    let other = Flow::new();
    let guard = WorkspaceGuard::existing(other.d.f.dir.path(), Duration::ZERO).unwrap();
    assert!(
        proof
            .validate_with_guard(&f.d.f.engine, &guard, 10, &budget())
            .is_err()
    );
    assert!(
        proof
            .validate_history_with_guard(&f.d.f.engine, &guard, &budget())
            .is_err()
    );
    drop(guard);
    f.declare("a");
    let guard = WorkspaceGuard::existing(f.d.f.dir.path(), Duration::ZERO).unwrap();
    assert!(
        proof
            .validate_with_guard(&f.d.f.engine, &guard, 10, &budget())
            .is_err()
    );
    proof
        .validate_history_with_guard(&f.d.f.engine, &guard, &budget())
        .unwrap();
    drop(guard);
    let replacement = NativeCoordination::provision(dummy_caller(&f.d));
    let mut caller = std::mem::replace(&mut f.d.f.engine, replacement).into_caller();
    caller.host.replace_inner(Box::new(ReadOnlyHost));
    f.d.f.engine = NativeCoordination::provision(caller);
    assert!(
        f.d.f
            .engine
            .controller_linked_selection(scope(&f), Mode::Current, 10, &budget())
            .is_err()
    );
    f.d.f
        .engine
        .controller_linked_selection(scope(&f), Mode::Historical, 0, &budget())
        .unwrap();
}
