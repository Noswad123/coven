//! Unexecuted matrix proofs over real Flow/verifier/owned-inventory fixtures.
use super::*;
use crate::coordination::native::tests::controller_support::DomainCountIo;
use crate::coordination::native::{LinkedSelectionMode, LinkedSelectionScope, SettlementClaim};
use crate::native_sources::artifacts::{OwnedArtifactStore, OwnedRawLeaf};
use crate::scope_guard::ScopePin;

fn controlled_flow() -> Flow {
    Flow::from_durable(DurableFixture::from_fixture(
        Fixture::with_selected_domain(None, true),
        false,
        None,
    ))
}
fn semantic_registry(f: &mut Flow) {
    let placeholder = NativeCoordination::provision(dummy_caller(&f.d));
    let mut caller = std::mem::replace(&mut f.d.f.engine, placeholder).into_caller();
    caller.host.map_inner(|base| {
        Box::new(Registry {
            epoch: ControllerSelectionGeneration::new(),
            base,
            on_source: RefCell::new(None),
            foreign: None,
        })
    });
    f.d.f.engine = NativeCoordination::provision(caller);
}
#[derive(Clone, Copy, Debug)]
enum Family {
    Consume,
    Verify,
    Human,
    Exclude,
}
enum Grant {
    Consume(TrustedContributionReview),
    Verify(TrustedIndependentReview),
    Human(TrustedHumanDecision),
    Exclude(TrustedRunOwner),
}
impl Grant {
    fn provision(
        family: Family,
        f: &Flow,
        operator: ExactRef,
        host: Box<dyn SemanticAuthority>,
    ) -> crate::Result<Self> {
        let guard = WorkspaceGuard::existing(f.d.f.dir.path(), Duration::ZERO)?;
        let caller = f.d.f.engine.caller();
        let batch = f.d.f.batch.batch_ref.clone();
        Ok(match family {
            Family::Consume => Self::Consume(TrustedContributionReview::provision(
                &guard, caller, batch, operator, host,
            )?),
            Family::Verify => Self::Verify(TrustedIndependentReview::provision(
                &guard, caller, batch, operator, host,
            )?),
            Family::Human => Self::Human(TrustedHumanDecision::provision(
                &guard, caller, batch, operator, host,
            )?),
            Family::Exclude => Self::Exclude(TrustedRunOwner::provision(
                &guard, caller, batch, operator, host,
            )?),
        })
    }
    fn authorization(&self) -> SemanticAuthorization<'_> {
        match self {
            Self::Consume(g) => SemanticAuthorization::Consume(g),
            Self::Verify(g) => SemanticAuthorization::Verify(g),
            Self::Human(g) => SemanticAuthorization::Human(g),
            Self::Exclude(g) => SemanticAuthorization::Exclude(g),
        }
    }
    fn public_call(
        &self,
        engine: &mut NativeCoordination,
        request: Request,
    ) -> NativeResult<MutationReport> {
        match self {
            Self::Consume(g) => engine.consume(request, g),
            Self::Verify(g) => engine.verify(request, g),
            Self::Human(g) => engine.human_decision(request, g),
            Self::Exclude(g) => engine.exclude(request, g),
        }
    }
}
struct CountAuthority {
    inner: Authority,
    calls: Rc<Cell<usize>>,
}
impl SemanticAuthority for CountAuthority {
    fn authorize(&self, r: &Request) -> crate::Result<()> {
        self.calls.set(self.calls.get() + 1);
        self.inner.authorize(r)
    }
    fn controller_identity(&self) -> crate::Result<&SemanticIdentity> {
        self.calls.set(self.calls.get() + 1);
        self.inner.controller_identity()
    }
    fn controller_snapshot(&self, r: &Request) -> crate::Result<SemanticSnapshot> {
        self.calls.set(self.calls.get() + 1);
        self.inner.controller_snapshot(r)
    }
}
fn authority_box(
    f: &Flow,
    r: &Request,
    operator: &ExactRef,
    calls: Rc<Cell<usize>>,
) -> Box<dyn SemanticAuthority> {
    let batch = &f.d.f.batch.batch_ref;
    let selection =
        f.d.f
            .engine
            .caller()
            .host
            .controller_semantic_selection_snapshot(SemanticSelectionBinding {
                request: r,
                batch,
                operator,
            })
            .unwrap();
    let identity = SemanticIdentity::new();
    let generation = SemanticGeneration::new();
    let approval =
        SemanticApproval::enroll(r, &identity, &generation, 10, 240010, selection).unwrap();
    Box::new(CountAuthority {
        inner: Authority {
            exact: r.clone(),
            identity,
            _generation: generation,
            approval,
        },
        calls,
    })
}
fn semantic_case(family: Family) -> (Flow, Request) {
    let mut f = controlled_flow();
    let request = match family {
        Family::Verify | Family::Human => {
            f.finish();
            if matches!(family, Family::Human) {
                let support = f.review_request("matrix-human-support", ReviewDecision::Pass, 10);
                let grants = f.grants();
                let report = f
                    .service(
                        &support,
                        SemanticAuthorization::Verify(&grants.review),
                        &storage::SystemEvidenceIo,
                    )
                    .unwrap();
                assert_eq!(report.receipt.outcome, Outcome::Recorded);
                f.human_request(
                    "matrix-human",
                    HumanDecision::Accept,
                    report.receipt.record_ref,
                    10,
                )
            } else {
                f.review_request("matrix-verify", ReviewDecision::Pass, 10)
            }
        }
        Family::Consume | Family::Exclude => {
            f.d.initialize();
            for name in ["c", "a", "b"] {
                f.declare(name);
            }
            f.reserve("c");
            for name in ["a", "b"] {
                f.reserve(name);
                f.admit(name);
            }
            if matches!(family, Family::Consume) {
                consume(&f, "a", "matrix-consume", f.revision())
            } else {
                req(
                    "matrix-exclude",
                    f.revision(),
                    10,
                    Control::Exclude(Exclude {
                        assignment_id: "a".into(),
                        reason: "explicit selected-owner exclusion".into(),
                    }),
                )
            }
        }
    };
    semantic_registry(&mut f);
    (f, request)
}

#[test]
fn matrix_all_four_grant_constructors_authorize_and_snapshot_deny_retirement_before_callbacks() {
    for family in [
        Family::Consume,
        Family::Verify,
        Family::Human,
        Family::Exclude,
    ] {
        let (f, request) = semantic_case(family);
        let operator = rf("matrix-semantic-operator");
        let calls = Rc::new(Cell::new(0));
        let grant = Grant::provision(
            family,
            &f,
            operator.clone(),
            authority_box(&f, &request, &operator, calls.clone()),
        )
        .unwrap();
        let auth = grant.authorization();
        auth.authorize(&request, f.d.f.engine.caller()).unwrap();
        auth.controller_snapshot(&request, f.d.f.engine.caller())
            .unwrap();
        assert!(calls.get() > 0, "{family:?}");
        // Prepare a genuine second approval before retirement, not a denied stub.
        let replacement = authority_box(&f, &request, &operator, calls.clone());
        let budget = unit();
        let clock = Clock(Rc::new(Cell::new(10)));
        let retained =
            f.d.f
                .engine
                .controller_semantic_context(&request, auth, &clock, &budget)
                .unwrap();
        retained.check(&budget).unwrap();
        f.d.f.selected_domain.select_intent().unwrap();
        let before = snapshot(f.d.f.dir.path());
        let usage = f.d.f.usage();
        calls.set(0);
        budget.check().unwrap();
        assert_eq!(
            retained.check(&budget).unwrap_err().code(),
            "scope_guard_retired",
            "{family:?}"
        );
        assert_eq!(
            auth.authorize(&request, f.d.f.engine.caller())
                .unwrap_err()
                .code(),
            "scope_guard_retired",
            "{family:?}"
        );
        assert_eq!(
            auth.controller_snapshot(&request, f.d.f.engine.caller())
                .err()
                .unwrap()
                .code(),
            "scope_guard_retired",
            "{family:?}"
        );
        assert_eq!(
            Grant::provision(family, &f, operator, replacement)
                .err()
                .unwrap()
                .code(),
            "scope_guard_retired",
            "{family:?}"
        );
        budget.check().unwrap();
        assert_eq!(calls.get(), 0, "{family:?}");
        assert_eq!(f.d.f.usage(), usage);
        assert_eq!(snapshot(f.d.f.dir.path()), before);
    }
}

#[test]
fn matrix_ordinary_consume_verify_human_exclude_services_never_replay_after_intent() {
    for family in [
        Family::Consume,
        Family::Verify,
        Family::Human,
        Family::Exclude,
    ] {
        let (mut f, request) = semantic_case(family);
        let operator = rf("matrix-ordinary-service");
        let calls = Rc::new(Cell::new(0));
        let grant = Grant::provision(
            family,
            &f,
            operator.clone(),
            authority_box(&f, &request, &operator, calls.clone()),
        )
        .unwrap();
        let auth = grant.authorization();
        let positive = f
            .service(&request, auth, &storage::SystemEvidenceIo)
            .unwrap();
        assert_eq!(positive.receipt.outcome, Outcome::Recorded, "{family:?}");
        assert_eq!(positive.durability, Durability::Committed, "{family:?}");
        assert!(store::load(f.d.f.engine.caller()).unwrap().entries[&request.request_id].confirmed);
        let budget = unit();
        f.d.f.selected_domain.select_intent().unwrap();
        let before = snapshot(f.d.f.dir.path());
        let usage = f.d.f.usage();
        calls.set(0);
        let io = DomainCountIo(Cell::new(0));
        budget.check().unwrap();
        assert_eq!(
            f.d.f
                .engine
                .service_with(&request, auth, &io)
                .unwrap_err()
                .reason,
            Reason::Unauthorized,
            "{family:?}"
        );
        assert_eq!(
            f.d.f
                .engine
                .controller_service_with(&request, auth, &budget, &io)
                .unwrap_err()
                .reason,
            Reason::Unauthorized,
            "{family:?}"
        );
        assert_eq!(
            grant
                .public_call(&mut f.d.f.engine, request.clone())
                .unwrap_err()
                .reason,
            Reason::Unauthorized,
            "{family:?}"
        );
        budget.check().unwrap();
        assert_eq!(calls.get(), 0, "{family:?}");
        assert_eq!(io.0.get(), 0);
        assert_eq!(f.d.f.usage(), usage);
        assert_eq!(snapshot(f.d.f.dir.path()), before);
    }
}

fn linked_scope(f: &Flow) -> LinkedSelectionScope {
    let batches = &f.d.f.engine.caller().batches;
    let old = batches
        .iter()
        .find(|b| b.batch_ref.id == "prior-batch")
        .unwrap();
    let new = batches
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
struct CountInventory {
    base: Box<dyn InventoryHost>,
    calls: Rc<Cell<usize>>,
}
impl InventoryHost for CountInventory {
    fn validate(
        &self,
        r: &InventoryRequirement<'_>,
        a: BudgetInventory,
    ) -> crate::Result<Vec<u64>> {
        self.calls.set(self.calls.get() + 1);
        self.base.validate(r, a)
    }
    fn validate_settlement(
        &self,
        r: &InventoryRequirement<'_>,
        a: BudgetInventory,
    ) -> crate::Result<Vec<u64>> {
        self.calls.set(self.calls.get() + 1);
        self.base.validate_settlement(r, a)
    }
}
fn count_inventory(f: &mut Flow) -> Rc<Cell<usize>> {
    let calls = Rc::new(Cell::new(0));
    let placeholder = NativeCoordination::provision(dummy_caller(&f.d));
    let mut caller = std::mem::replace(&mut f.d.f.engine, placeholder).into_caller();
    caller.inventory.map_inner(|base| {
        Box::new(CountInventory {
            base,
            calls: calls.clone(),
        })
    });
    f.d.f.engine = NativeCoordination::provision(caller);
    calls
}

#[test]
fn matrix_linked_current_history_and_predecessor_predicates_cannot_outlive_intent() {
    let mut f = controlled_flow();
    let calls = count_inventory(&mut f);
    let mut predecessor = None;
    f.linked_verifier_no_execution(true, |f, _, _| {
        let budget = unit();
        let proof =
            f.d.f
                .engine
                .controller_linked_selection(
                    linked_scope(f),
                    LinkedSelectionMode::Predecessor,
                    10,
                    &budget,
                )
                .unwrap();
        proof.check(10, &budget).unwrap();
        assert!(proof.predecessor_no_execution());
        assert!(proof.selection_records().unwrap().is_none());
        budget.check().unwrap();
        predecessor = Some(proof);
    });
    f.declare("d");
    let scope = linked_scope(&f);
    let budget = unit();
    let current =
        f.d.f
            .engine
            .controller_linked_selection(scope.clone(), LinkedSelectionMode::Current, 10, &budget)
            .unwrap();
    let historical =
        f.d.f
            .engine
            .controller_linked_selection(scope.clone(), LinkedSelectionMode::Historical, 0, &budget)
            .unwrap();
    current.check(10, &budget).unwrap();
    let guard = budget.guard(f.d.f.dir.path()).unwrap();
    current
        .validate_with_guard(&f.d.f.engine, &guard, 10, &budget)
        .unwrap();
    historical
        .validate_history_with_guard(&f.d.f.engine, &guard, &budget)
        .unwrap();
    assert!(current.selection_records().unwrap().is_some());
    assert!(historical.selection_records().unwrap().is_some());
    assert!(predecessor.as_ref().unwrap().predecessor_no_execution());
    assert!(calls.get() > 0);
    f.d.f.selected_domain.select_intent().unwrap();
    calls.set(0);
    let before = snapshot(f.d.f.dir.path());
    let usage = f.d.f.budget.inventory(&guard).unwrap();
    budget.check().unwrap();
    for proof in [&current, &historical, predecessor.as_ref().unwrap()] {
        assert_eq!(
            proof.check(10, &budget).unwrap_err().reason,
            Reason::Unauthorized
        );
        assert_eq!(
            proof.selection_records().err().unwrap().code(),
            "scope_guard_retired"
        );
        assert!(!proof.predecessor_no_execution());
    }
    assert_eq!(
        current
            .validate_with_guard(&f.d.f.engine, &guard, 10, &budget)
            .unwrap_err()
            .reason,
        Reason::Unauthorized
    );
    assert_eq!(
        historical
            .validate_history_with_guard(&f.d.f.engine, &guard, &budget)
            .unwrap_err()
            .reason,
        Reason::Unauthorized
    );
    assert_eq!(
        f.d.f
            .engine
            .controller_linked_history_with_guard(scope, &guard, &budget)
            .err()
            .unwrap()
            .reason,
        Reason::Unauthorized
    );
    budget.check().unwrap();
    assert_eq!(calls.get(), 0);
    assert_eq!(f.d.f.budget.inventory(&guard).unwrap(), usage);
    assert_eq!(snapshot(f.d.f.dir.path()), before);
}

#[test]
fn matrix_full_native_claim_settlement_and_retained_read_latch_deny_intent() {
    let mut f = controlled_flow();
    f.prior_verifier_no_execution();
    let calls = count_inventory(&mut f);
    let scope = linked_scope(&f);
    let history = store::load(f.d.f.engine.caller()).unwrap();
    let slot = history.state.slot(&scope.predecessor).unwrap();
    assert!(slot.proven_no_execution());
    assert_eq!(slot.effects.len(), 1);
    assert!(!slot.facts.receipts.is_empty());
    let effect = &slot.effects[0];
    let claim = SettlementClaim {
        caller: scope.predecessor.clone(),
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
    };
    let budget = unit();
    let guard = budget.guard(f.d.f.dir.path()).unwrap();
    let claims = [claim];
    let proof =
        f.d.f
            .engine
            .closed_scope_settlement(&[scope.predecessor.clone()], &claims, &guard, &budget)
            .unwrap();
    f.d.f
        .engine
        .validate_closed_scope_settlement(&proof, &guard, &budget)
        .unwrap();
    proof.check_domain().unwrap();
    assert!(calls.get() > 0);
    f.d.f.selected_domain.select_intent().unwrap();
    calls.set(0);
    let before = snapshot(f.d.f.dir.path());
    let usage = f.d.f.budget.inventory(&guard).unwrap();
    budget.check().unwrap();
    assert_eq!(
        proof.check_domain().unwrap_err().code(),
        "scope_guard_retired"
    );
    assert_eq!(
        f.d.f
            .engine
            .validate_closed_scope_settlement(&proof, &guard, &budget)
            .unwrap_err()
            .reason,
        Reason::Unauthorized
    );
    assert_eq!(
        f.d.f
            .engine
            .closed_scope_settlement(&[scope.predecessor], &claims, &guard, &budget)
            .err()
            .unwrap()
            .reason,
        Reason::Unauthorized
    );
    budget.check().unwrap();
    assert_eq!(calls.get(), 0);
    assert_eq!(f.d.f.budget.inventory(&guard).unwrap(), usage);
    assert_eq!(snapshot(f.d.f.dir.path()), before);
}

#[test]
fn matrix_predecessor_immediately_live_before_intent_denies_every_retained_authority_use() {
    let mut f = controlled_flow();
    let calls = count_inventory(&mut f);
    f.linked_verifier_before_bind(true, |_, _, _| {});
    let scope = linked_scope(&f);
    let budget = unit();
    let proof = f
        .d
        .f
        .engine
        .controller_linked_selection(scope.clone(), LinkedSelectionMode::Predecessor, 10, &budget)
        .unwrap();
    let guard = budget.guard(f.d.f.dir.path()).unwrap();
    proof.check(10, &budget).unwrap();
    proof
        .validate_with_guard(&f.d.f.engine, &guard, 10, &budget)
        .unwrap();
    assert!(proof.predecessor_no_execution());
    assert!(proof.selection_records().unwrap().is_none());
    assert!(calls.get() > 0);
    budget.check().unwrap();
    // No bind, profile installation, native epoch invalidation or clock expiry
    // intervenes between this positive validation and domain retirement.
    f.d.f.selected_domain.select_intent().unwrap();
    calls.set(0);
    let before = snapshot(f.d.f.dir.path());
    let usage = f.d.f.budget.inventory(&guard).unwrap();
    assert_eq!(
        proof.check(10, &budget).unwrap_err().reason,
        Reason::Unauthorized
    );
    assert_eq!(
        proof.selection_records().err().unwrap().code(),
        "scope_guard_retired"
    );
    assert!(!proof.predecessor_no_execution());
    assert_eq!(
        proof
            .validate_with_guard(&f.d.f.engine, &guard, 10, &budget)
            .unwrap_err()
            .reason,
        Reason::Unauthorized
    );
    assert_eq!(
        f.d.f
            .engine
            .controller_linked_selection(scope, LinkedSelectionMode::Predecessor, 10, &budget)
            .err()
            .unwrap()
            .reason,
        Reason::Unauthorized
    );
    budget.check().unwrap();
    assert_eq!(calls.get(), 0);
    assert_eq!(f.d.f.budget.inventory(&guard).unwrap(), usage);
    assert_eq!(snapshot(f.d.f.dir.path()), before);
}

struct CountOwned {
    base: FlowOwnership,
    calls: Rc<Cell<usize>>,
}
impl RawInventoryHost for CountOwned {
    fn validate_owned(&self, r: &RawOwnershipRequirement<'_>) -> crate::Result<OwnedArtifactStore> {
        self.calls.set(self.calls.get() + 1);
        self.base.validate_owned(r)
    }
}
struct RawCase {
    root: serde_json::Value,
    directory: serde_json::Value,
    leaf: OwnedRawLeaf,
    tip: ExactRef,
}
fn raw_case(f: &Flow) -> RawCase {
    let catalog = f.d.disk.catalog().unwrap();
    let evidence = f.d.disk.evidence().unwrap();
    let selection = catalog["raw_selections"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["directory"] == "state/coordination-native-v1/raw-flow-a")
        .unwrap();
    let published = evidence["raw_publications"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["leaf"]["relative"] == selection["leaf"])
        .unwrap();
    RawCase {
        root: catalog["root_identity"].clone(),
        directory: selection["directory_identity"].clone(),
        leaf: OwnedRawLeaf {
            reference: serde_json::from_value(selection["reference"].clone()).unwrap(),
            bytes: selection["bytes"].as_u64().unwrap() as usize,
            file_identity: published["leaf"]["identity"].clone(),
            committed: true,
        },
        tip: serde_json::from_value(evidence["tip"].clone()).unwrap(),
    }
}
fn restore_raw(
    f: &Flow,
    data: &RawCase,
    pin: &ScopePin,
    owner: &CountOwned,
) -> crate::Result<ArtifactStore> {
    let guard = WorkspaceGuard::existing(f.d.f.dir.path(), Duration::ZERO)?;
    ArtifactStore::restore_owned(
        &guard,
        f.d.f.engine.caller().workspace.clone(),
        "authority",
        "flow-a",
        data.root.clone(),
        data.directory.clone(),
        vec![data.leaf.clone()],
        &data.tip,
        f.d.f.budget.clone(),
        pin,
        owner,
    )
}
fn flow_with_raw() -> Flow {
    let mut f = controlled_flow();
    f.d.initialize();
    for n in ["c", "a"] {
        f.declare(n);
    }
    f.reserve("c");
    f.reserve("a");
    f.admit("a");
    f
}

#[test]
fn matrix_actual_owned_restore_retired_scope_precedes_leaf_read_and_owner_callback() {
    let f = flow_with_raw();
    let data = raw_case(&f);
    let pin = f.d.f.selected_domain.pin().unwrap();
    let calls = Rc::new(Cell::new(0));
    let owner = CountOwned {
        base: FlowOwnership(f.d.disk.clone(), pin.fork().unwrap()),
        calls: calls.clone(),
    };
    let restored = restore_raw(&f, &data, &pin, &owner).unwrap();
    restored.require_scope(&pin).unwrap();
    restored.require_budget(&f.d.f.budget).unwrap();
    assert_eq!(calls.get(), 1);
    let budget = unit();
    f.d.f.selected_domain.select_intent().unwrap();
    calls.set(0);
    let path =
        f.d.f
            .dir
            .path()
            .join("state/coordination-native-v1/raw-flow-a/0.raw");
    let saved = path.with_extension("saved");
    fs::rename(&path, &saved).unwrap();
    let before = f.d.f.usage();
    budget.check().unwrap();
    assert_eq!(
        restore_raw(&f, &data, &pin, &owner).err().unwrap().code(),
        "scope_guard_retired"
    );
    budget.check().unwrap();
    assert_eq!(calls.get(), 0);
    assert_eq!(f.d.f.usage(), before);
    fs::rename(saved, path).unwrap();
}

#[test]
fn matrix_actual_owned_decoder_cannot_approve_equal_request_under_foreign_scope() {
    let f = flow_with_raw();
    let other = Fixture::with_selected_domain(None, true);
    let data = raw_case(&f);
    let pin = f.d.f.selected_domain.pin().unwrap();
    let foreign = other.selected_domain.pin().unwrap();
    let calls = Rc::new(Cell::new(0));
    let owner = CountOwned {
        base: FlowOwnership(f.d.disk.clone(), pin.fork().unwrap()),
        calls: calls.clone(),
    };
    restore_raw(&f, &data, &pin, &owner).unwrap();
    calls.set(0);
    let budget = unit();
    let before = f.d.f.usage();
    assert_eq!(
        restore_raw(&f, &data, &foreign, &owner)
            .err()
            .unwrap()
            .code(),
        "native_sources_owned_scope_mismatch"
    );
    budget.check().unwrap();
    assert_eq!(
        calls.get(),
        1,
        "the real full decoder must run before exact approval/pin comparison"
    );
    assert_eq!(f.d.f.usage(), before);
}

#[test]
fn matrix_real_result_and_observation_imports_fresh_or_confirmed_deny_intent() {
    for kind in ["result", "observation"] {
        for confirmed in [false, true] {
            let mut f = flow_with_raw();
            let header = header(&f.d, "matrix-native-kind", "a", f.revision());
            let evidence = proof(&f.d, kind, "a", 10);
            assert!(evidence.record()["verified_at_unix_ms"].as_u64().is_some());
            if confirmed {
                let report = import(
                    &mut f.d,
                    header.clone(),
                    &evidence,
                    &storage::SystemEvidenceIo,
                )
                .unwrap();
                assert_eq!(report.receipt.outcome, Outcome::Recorded);
                assert_eq!(report.durability, Durability::Committed);
            }
            let budget = unit();
            f.d.f.selected_domain.select_intent().unwrap();
            let before = snapshot(f.d.f.dir.path());
            let usage = f.d.f.usage();
            let io = DomainCountIo(Cell::new(0));
            budget.check().unwrap();
            assert_eq!(
                f.d.f
                    .engine
                    .import_with(header.clone(), &evidence, &io)
                    .unwrap_err()
                    .reason,
                Reason::Unauthorized
            );
            assert_eq!(
                f.d.f
                    .engine
                    .controller_import_with(header, &evidence, &budget, &io)
                    .unwrap_err()
                    .reason,
                Reason::Unauthorized
            );
            budget.check().unwrap();
            assert_eq!(io.0.get(), 0);
            assert_eq!(f.d.f.usage(), usage);
            assert_eq!(snapshot(f.d.f.dir.path()), before);
        }
    }
}

#[test]
fn matrix_full_claim_fixture_captured_member_cannot_restore_caller_after_intent() {
    let mut f = controlled_flow();
    f.prior_verifier_no_execution();
    let member = f.d.f.selected_domain.member().unwrap();
    let old = f.d.f.engine.caller();
    let root = old.root.clone();
    let workspace = old.workspace.clone();
    let authority = old.authority.clone();
    let batches = old.batches.clone();
    let budget = unit();
    let make = |domain| {
        let guard = WorkspaceGuard::existing(&root, Duration::ZERO).unwrap();
        TrustedCoordinationCaller::provision(
            &guard,
            domain,
            authority.clone(),
            workspace.clone(),
            batches.clone(),
            Box::new(Host {
                profiles: vec![],
                sources: vec![],
                authorized: f.d.f.authorized.clone(),
                twin: None,
                choice: f.d.f.choice.clone(),
            }),
            Box::new(f.d.disk.clone()),
            f.d.f.budget.clone(),
        )
    };
    let restored = make(member.fork().unwrap()).unwrap();
    restored.domain.admit().unwrap().check().unwrap();
    f.d.f.selected_domain.select_intent().unwrap();
    let before = snapshot(&root);
    budget.check().unwrap();
    assert_eq!(make(member).err().unwrap().code(), "scope_guard_retired");
    budget.check().unwrap();
    assert_eq!(snapshot(&root), before);
}
