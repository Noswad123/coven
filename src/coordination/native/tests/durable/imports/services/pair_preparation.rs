//! Stage A: actual controlled facts and typed Consume authority, then terminal
//! native-pair preparation. No worker/producer process or native application run.
use super::*;
use crate::coordination::native::store::pair_preparation_lab::{
    ConsumeLaboratory, ConsumePreparation, LabObservation, LabRoute, PairAudit, UnsupportedLabRoute,
};
use crate::coordination::native::tests::durable::host_pair_protocol::native_bridge::{
    LabHost, NativeLab,
};
use std::{collections::BTreeMap, io::Read};

fn root() -> tempfile::TempDir {
    tempfile::tempdir().unwrap()
}
fn resources(dir: &Path) -> LabHost {
    LabHost::enroll(dir, 1).unwrap()
}
fn lab<'b>(
    host: LabHost,
    f: &Flow,
    request: &Request,
    budget: &'b EffectBudget,
    generation: u64,
) -> NativeLab<'b> {
    host.bind(LabRoute::select(f.d.f.engine.caller(), request, budget, generation).unwrap())
}
fn prepare(
    f: &mut Flow,
    request: &Request,
    grant: &TrustedContributionReview,
    context: &ControllerSemanticContext<'_>,
    budget: &EffectBudget,
    lab: &mut dyn ConsumeLaboratory,
) -> NativeResult<LabObservation> {
    f.d.f
        .engine
        .controller_prepare_consume_lab(ConsumePreparation {
            request,
            authorization: SemanticAuthorization::Consume(grant),
            context,
            budget,
            laboratory: lab,
        })
}
fn reason<T>(result: NativeResult<T>, expected: Reason) {
    match result {
        Err(error) => assert_eq!(error.reason, expected),
        Ok(_) => panic!("unexpected native preparation success"),
    }
}
fn code<T>(result: crate::Result<T>, expected: &str) {
    match result {
        Err(error) => assert_eq!(error.code(), expected),
        Ok(_) => panic!("unexpected lab success"),
    }
}
fn source_snapshot(f: &Flow) -> (BTreeMap<PathBuf, String>, BudgetInventory) {
    let base = f.d.f.dir.path();
    let mut pending = vec![base.to_path_buf()];
    let mut files = BTreeMap::new();
    let mut total = 0u64;
    while let Some(dir) = pending.pop() {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            let m = fs::symlink_metadata(&path).unwrap();
            assert!(!m.file_type().is_symlink());
            if m.is_dir() {
                pending.push(path);
            } else {
                assert!(m.is_file());
                total = total.checked_add(m.len()).unwrap();
                assert!(total <= 64 * 1024 * 1024 && files.len() < 1024);
                let mut raw = Vec::new();
                File::open(&path)
                    .unwrap()
                    .take(m.len() + 1)
                    .read_to_end(&mut raw)
                    .unwrap();
                assert_eq!(raw.len() as u64, m.len());
                files.insert(
                    path.strip_prefix(base).unwrap().into(),
                    crate::native_delivery::raw_sha256(&raw),
                );
            }
        }
    }
    let guard = WorkspaceGuard::existing(base, Duration::ZERO).unwrap();
    (files, f.d.f.budget.inventory(&guard).unwrap())
}
fn check_lab_result(observation: &LabObservation, lab: &NativeLab<'_>) {
    assert!(
        observation.audit.stage_bytes.len() <= 4096
            && observation.audit.confirm_bytes.len() <= 4096,
        "genuine Consume pair is incompatible with the fixed kernel bound; no lab FS proof"
    );
    let run = observation
        .lab_result
        .as_ref()
        .expect("positive bridge proof requires actual lab FS ACK");
    assert_eq!(
        (
            run.witness_syncs,
            run.payload_syncs,
            run.publication_syncs,
            run.cleanup_syncs
        ),
        (3, 2, 2, 2)
    );
    assert_eq!(
        lab.payloads().unwrap(),
        (
            observation.audit.stage_bytes.clone(),
            observation.audit.confirm_bytes.clone()
        )
    );
    assert_eq!(lab.state().0, "spent");
    assert_eq!(lab.cold_is_data_only().unwrap(), (3, 128 * 1024));
    eprintln!(
        "NATIVE_CONSUME_PREPARED={}",
        json!({"stage_bytes":observation.audit.stage_bytes.len(),
        "confirm_bytes":observation.audit.confirm_bytes.len(),"kernel_payload_limit":4096,
        "stage_ref":observation.audit.stage_ref,"confirm_ref":observation.audit.confirm_ref,
        "kernel_state":lab.state().0,"source_native_apply_success":false})
    );
    eprintln!(
        "NATIVE_LAB_FS_ACK={}",
        json!({"syncs":[run.witness_syncs,run.payload_syncs,run.publication_syncs,run.cleanup_syncs],
        "exact_native_payloads":true,"spent":true,"cold_ledger_records":3,"source_native_apply_success":false})
    );
}

#[test]
fn consume_preparation_uses_verified_facts_and_typed_authorization() {
    let (mut f, _) = fixture(None);
    let r = consume(&f, "a", "lab-consume", f.revision());
    let (grant, _) = authority(&f, &r, 240010);
    let dir = root();
    let host = resources(dir.path());
    let budget = unit();
    let clock = Clock(Rc::new(Cell::new(10)));
    let context = f
        .d
        .f
        .engine
        .controller_semantic_context(&r, SemanticAuthorization::Consume(&grant), &clock, &budget)
        .unwrap();
    let mut lab = lab(host, &f, &r, &budget, 1);
    let out = prepare(&mut f, &r, &grant, &context, &budget, &mut lab).unwrap();
    let stage: Frame = decode(&out.audit.stage_bytes).unwrap();
    assert_eq!(stage.receipt.as_ref().unwrap().outcome, Outcome::Recorded);
    let record = stage.record.as_ref().unwrap();
    assert_eq!(record.kind, "consume");
    assert!(!record.source_checks.is_empty());
    let consumption: ConsumptionRecord = serde_json::from_value(record.payload.clone()).unwrap();
    assert_eq!(
        consumption.operator_ref,
        *SemanticAuthorization::Consume(&grant).operator()
    );
    assert!(!consumption.source_check_refs.is_empty());
    assert!(f.state().contributions.is_empty());
    check_lab_result(&out, &lab);
    assert_eq!(
        context.postcheck(&budget).unwrap_err().code(),
        "controller_semantic_not_fresh_committed"
    );
}

#[test]
fn consume_requires_matching_real_grant_and_contributor_facts() {
    let (mut f, _) = fixture(None);
    let r = consume(&f, "a", "lab-exact-authority", f.revision());
    let other = consume(&f, "b", "other-authority", f.revision());
    let (grant, _) = authority(&f, &r, 240010);
    let (foreign, _) = authority(&f, &other, 240010);
    let dir = root();
    let host = resources(dir.path());
    let budget = unit();
    let clock = Clock(Rc::new(Cell::new(10)));
    let context = f
        .d
        .f
        .engine
        .controller_semantic_context(&r, SemanticAuthorization::Consume(&grant), &clock, &budget)
        .unwrap();
    let mut lab = lab(host, &f, &r, &budget, 1);
    reason(
        prepare(&mut f, &r, &foreign, &context, &budget, &mut lab),
        Reason::Unauthorized,
    );
    budget.check().unwrap();
    assert_eq!(lab.state(), ("fresh", false, 0));
    reason(
        f.d.f.engine.controller_apply_with(
            &encode(&r).unwrap(),
            &budget,
            &storage::SystemEvidenceIo,
        ),
        Reason::Unauthorized,
    );
}

#[test]
fn consume_scope_and_request_substitution_are_denied_before_pair() {
    for cross_root in [false, true] {
        let (mut f, _) = fixture(None);
        let r = consume(&f, "a", "lab-scope", f.revision());
        let (other, _) = fixture(None);
        let (grant, _) = authority(&f, &r, 240010);
        let dir = root();
        let host = resources(dir.path());
        let budget = unit();
        let mut changed = r.clone();
        changed.request_id = "changed-request".into();
        let route = if cross_root {
            LabRoute::select(other.d.f.engine.caller(), &r, &budget, 1).unwrap()
        } else {
            LabRoute::select(f.d.f.engine.caller(), &changed, &budget, 1).unwrap()
        };
        let mut lab = host.bind(route);
        let clock = Clock(Rc::new(Cell::new(10)));
        let context =
            f.d.f
                .engine
                .controller_semantic_context(
                    &r,
                    SemanticAuthorization::Consume(&grant),
                    &clock,
                    &budget,
                )
                .unwrap();
        reason(
            prepare(&mut f, &r, &grant, &context, &budget, &mut lab),
            Reason::Unauthorized,
        );
        budget.check().unwrap();
        assert_eq!(lab.state(), ("fresh", false, 0));
    }
    let (mut f, _) = fixture(None);
    let r = consume(&f, "a", "lab-overlap", f.revision());
    let (grant, _) = authority(&f, &r, 240010);
    let host = resources(f.d.f.dir.path()); // Deliberately invalid lab placement.
    let budget = unit();
    let clock = Clock(Rc::new(Cell::new(10)));
    let context = f
        .d
        .f
        .engine
        .controller_semantic_context(&r, SemanticAuthorization::Consume(&grant), &clock, &budget)
        .unwrap();
    let mut lab = lab(host, &f, &r, &budget, 1);
    let out = prepare(&mut f, &r, &grant, &context, &budget, &mut lab).unwrap();
    code(out.lab_result, "lab_directory_overlap");
    assert_eq!(lab.state(), ("fresh", false, 0));
}

struct LeaveStage {
    links: Cell<usize>,
}
impl EvidenceIo for LeaveStage {
    fn link(&self, a: &Path, b: &Path) -> std::io::Result<()> {
        self.links.set(self.links.get() + 1);
        if self.links.get() == 2 {
            Err(std::io::Error::other("controlled confirm-link refusal"))
        } else {
            fs::hard_link(a, b)
        }
    }
}
#[test]
fn consume_cas_and_pending_prefix_refuse_before_lab() {
    for pending in [false, true] {
        let (mut f, _) = fixture(None);
        let r = consume(&f, "a", "lab-cas", f.revision());
        if pending {
            let request = f.d.f.bind("pending-setup", f.revision(), 10);
            let io = LeaveStage {
                links: Cell::new(0),
            };
            reason(f.d.apply_with(&request, &io), Reason::StorageUncertain);
            assert_eq!(io.links.get(), 2);
            assert!(
                store::load(f.d.f.engine.caller())
                    .unwrap()
                    .pending
                    .is_some()
            );
        } else {
            assert_eq!(
                f.consume("b", 10, "advance-source").receipt.outcome,
                Outcome::Recorded
            );
        }
        let (grant, _) = authority(&f, &r, 240010);
        let dir = root();
        let host = resources(dir.path());
        let budget = unit();
        let clock = Clock(Rc::new(Cell::new(10)));
        let context =
            f.d.f
                .engine
                .controller_semantic_context(
                    &r,
                    SemanticAuthorization::Consume(&grant),
                    &clock,
                    &budget,
                )
                .unwrap();
        let mut lab = lab(host, &f, &r, &budget, 1);
        reason(
            prepare(&mut f, &r, &grant, &context, &budget, &mut lab),
            if pending {
                Reason::StorageUncertain
            } else {
                Reason::RevisionConflict
            },
        );
        budget.check().unwrap();
        assert_eq!(lab.state(), ("fresh", false, 0));
    }
}

#[test]
fn consume_historical_key_never_replays_into_lab() {
    let (mut f, _) = fixture(None);
    let r = consume(&f, "a", "historical-lab", f.revision());
    assert_eq!(
        f.consume("a", 10, "historical-lab").receipt.outcome,
        Outcome::Recorded
    );
    let (grant, _) = authority(&f, &r, 240010);
    let dir = root();
    let host = resources(dir.path());
    let before = source_snapshot(&f);
    let budget = unit();
    let clock = Clock(Rc::new(Cell::new(10)));
    let context = f
        .d
        .f
        .engine
        .controller_semantic_context(&r, SemanticAuthorization::Consume(&grant), &clock, &budget)
        .unwrap();
    let mut lab = lab(host, &f, &r, &budget, 1);
    reason(
        prepare(&mut f, &r, &grant, &context, &budget, &mut lab),
        Reason::KeyConflict,
    );
    budget.check().unwrap();
    assert_eq!(source_snapshot(&f), before);
    assert_eq!(lab.state(), ("fresh", false, 0));
}

#[test]
fn consume_source_callback_revocation_prevents_prepared_view() {
    let slot = Rc::new(RefCell::new(
        None::<crate::coordination::native::ControllerSelectionRevocation>,
    ));
    let action = slot.clone();
    let (mut f, revoke) = fixture(Some(Box::new(move || {
        action.borrow_mut().take().unwrap().invalidate()
    })));
    *slot.borrow_mut() = Some(revoke);
    let r = consume(&f, "a", "lab-callback", f.revision());
    let (grant, _) = authority(&f, &r, 240010);
    let dir = root();
    let host = resources(dir.path());
    let budget = unit();
    let clock = Clock(Rc::new(Cell::new(10)));
    let context = f
        .d
        .f
        .engine
        .controller_semantic_context(&r, SemanticAuthorization::Consume(&grant), &clock, &budget)
        .unwrap();
    let mut lab = lab(host, &f, &r, &budget, 1);
    reason(
        prepare(&mut f, &r, &grant, &context, &budget, &mut lab),
        Reason::ReviewBlocked,
    );
    budget.check().unwrap();
    assert!(slot.borrow().is_none());
    assert_eq!(lab.state(), ("fresh", false, 0));
}

#[test]
fn consume_rejected_and_other_families_have_no_lab_result() {
    let (mut f, _) = fixture(None);
    let mut r = consume(&f, "a", "lab-missing-fact", f.revision());
    if let Control::Consume(ref mut p) = r.control {
        p.seal_ref = rf("not-the-verified-seal");
    }
    let (grant, _) = authority(&f, &r, 240010);
    let dir = root();
    let host = resources(dir.path());
    let budget = unit();
    let clock = Clock(Rc::new(Cell::new(10)));
    let context = f
        .d
        .f
        .engine
        .controller_semantic_context(&r, SemanticAuthorization::Consume(&grant), &clock, &budget)
        .unwrap();
    let mut lab = lab(host, &f, &r, &budget, 1);
    reason(
        prepare(&mut f, &r, &grant, &context, &budget, &mut lab),
        Reason::ReviewBlocked,
    );
    budget.check().unwrap();
    assert_eq!(lab.state(), ("fresh", false, 0));
    let other: Vec<_> = store::load(f.d.f.engine.caller())
        .unwrap()
        .entries
        .values()
        .filter_map(|e| e.stage.request.as_ref())
        .filter(|r| !matches!(&r.control, Control::Consume(_)))
        .cloned()
        .collect();
    assert!(
        other
            .iter()
            .any(|r| matches!(&r.control, Control::ImportNative(_)))
    );
    for request in other {
        reason(
            prepare(&mut f, &request, &grant, &context, &budget, &mut lab),
            Reason::Unauthorized,
        );
    }
    assert_eq!(lab.state(), ("fresh", false, 0));
}

#[test]
fn consume_native_encoding_has_actual_lab_fs_ack() {
    let (mut f, _) = fixture(None);
    let r = consume(&f, "a", "lab-native-bytes", f.revision());
    let (grant, _) = authority(&f, &r, 240010);
    let dir = root();
    let host = resources(dir.path());
    let budget = unit();
    let clock = Clock(Rc::new(Cell::new(10)));
    let context = f
        .d
        .f
        .engine
        .controller_semantic_context(&r, SemanticAuthorization::Consume(&grant), &clock, &budget)
        .unwrap();
    let mut lab = lab(host, &f, &r, &budget, 1);
    let out = prepare(&mut f, &r, &grant, &context, &budget, &mut lab).unwrap();
    let stage: Frame = decode(&out.audit.stage_bytes).unwrap();
    let confirm: Frame = decode(&out.audit.confirm_bytes).unwrap();
    assert_eq!(stage.request.as_ref(), Some(&r));
    assert_eq!(stage.phase, Phase::Stage);
    assert_eq!(confirm.phase, Phase::Confirm);
    assert_eq!(confirm.previous_ref.as_ref(), Some(&out.audit.stage_ref));
    assert_eq!(confirm.stage_ref.as_ref(), Some(&out.audit.stage_ref));
    assert_eq!(encode(&stage).unwrap(), out.audit.stage_bytes);
    assert_eq!(encode(&confirm).unwrap(), out.audit.confirm_bytes);
    assert_eq!(
        reference(Domain::Frame, &stage).unwrap(),
        out.audit.stage_ref
    );
    assert_eq!(
        reference(Domain::Frame, &confirm).unwrap(),
        out.audit.confirm_ref
    );
    check_lab_result(&out, &lab);
}

#[test]
fn consume_lab_io_and_preparation_leave_source_unchanged() {
    let (mut f, _) = fixture(None);
    let r = consume(&f, "a", "lab-source-unchanged", f.revision());
    let (grant, _) = authority(&f, &r, 240010);
    let dir = root();
    let host = resources(dir.path());
    let before = source_snapshot(&f);
    let budget = unit();
    let clock = Clock(Rc::new(Cell::new(10)));
    let context = f
        .d
        .f
        .engine
        .controller_semantic_context(&r, SemanticAuthorization::Consume(&grant), &clock, &budget)
        .unwrap();
    let mut lab = lab(host, &f, &r, &budget, 1);
    let out = prepare(&mut f, &r, &grant, &context, &budget, &mut lab).unwrap();
    assert_eq!(source_snapshot(&f), before);
    assert!(
        !store::load(f.d.f.engine.caller())
            .unwrap()
            .entries
            .contains_key(&r.request_id)
    );
    check_lab_result(&out, &lab);
}

#[test]
fn consume_replacement_budget_and_reused_route_refuse() {
    {
        let (mut f, _) = fixture(None);
        let r = consume(&f, "a", "lab-original-unit", f.revision());
        let (grant, _) = authority(&f, &r, 240010);
        let dir = root();
        let host = resources(dir.path());
        let budget = unit();
        let clock = Clock(Rc::new(Cell::new(10)));
        let context =
            f.d.f
                .engine
                .controller_semantic_context(
                    &r,
                    SemanticAuthorization::Consume(&grant),
                    &clock,
                    &budget,
                )
                .unwrap();
        let mut lab = lab(host, &f, &r, &budget, 1);
        let replacement = unit();
        reason(
            prepare(&mut f, &r, &grant, &context, &replacement, &mut lab),
            Reason::Unauthorized,
        );
        reason(
            prepare(&mut f, &r, &grant, &context, &budget, &mut lab),
            Reason::Unauthorized,
        );
        assert_eq!(lab.state(), ("fresh", false, 0));
        budget.check().unwrap();
    }

    // A second, genuine preparation must not acquire the already-spent route's
    // nonce by changing a callback getter after the first claim.
    let (mut f, _) = fixture(None);
    let r = consume(&f, "a", "lab-route-switch", f.revision());
    let (grant, _) = authority(&f, &r, 240010);
    let dir = root();
    let host = resources(dir.path());
    let budget = unit();
    let clock = Clock(Rc::new(Cell::new(10)));
    let first = f
        .d
        .f
        .engine
        .controller_semantic_context(&r, SemanticAuthorization::Consume(&grant), &clock, &budget)
        .unwrap();
    let mut prior = lab(host, &f, &r, &budget, 1);
    let first_out = prepare(&mut f, &r, &grant, &first, &budget, &mut prior).unwrap();
    check_lab_result(&first_out, &prior);
    let context = f
        .d
        .f
        .engine
        .controller_semantic_context(&r, SemanticAuthorization::Consume(&grant), &clock, &budget)
        .unwrap();
    let route = LabRoute::select(f.d.f.engine.caller(), &r, &budget, 1).unwrap();
    let mut switched = SwitchRoute {
        first: route,
        later: prior,
        calls: Cell::new(0),
    };
    let out = prepare(&mut f, &r, &grant, &context, &budget, &mut switched).unwrap();
    code(out.lab_result, "lab_view_binding");
    assert_eq!(switched.calls.get(), 1);
}

struct SwitchRoute<'b> {
    first: LabRoute<'b>,
    later: NativeLab<'b>,
    calls: Cell<usize>,
}
impl ConsumeLaboratory for SwitchRoute<'_> {
    fn route(&self) -> &LabRoute<'_> {
        self.calls.set(self.calls.get() + 1);
        if self.calls.get() == 1 {
            &self.first
        } else {
            self.later.route()
        }
    }
    fn accept(
        &mut self,
        view: crate::coordination::native::store::PreparedNativePair<'_, '_>,
    ) -> crate::Result<crate::coordination::native::store::pair_preparation_lab::LabRun> {
        self.later.accept(view)
    }
}

#[test]
fn consume_original_stop_and_approval_expiry_have_no_pair() {
    for stopped in [false, true] {
        let (mut f, _) = fixture(None);
        let r = consume(&f, "a", "lab-stop-expiry", f.revision());
        let (grant, _) = authority(&f, &r, 240010);
        let dir = root();
        let host = resources(dir.path());
        let budget = unit();
        let time = Rc::new(Cell::new(10));
        let clock = Clock(time.clone());
        let context =
            f.d.f
                .engine
                .controller_semantic_context(
                    &r,
                    SemanticAuthorization::Consume(&grant),
                    &clock,
                    &budget,
                )
                .unwrap();
        let mut lab = lab(host, &f, &r, &budget, 1);
        if stopped {
            budget.stop_for_controlled_test();
        } else {
            time.set(240011);
        }
        reason(
            prepare(&mut f, &r, &grant, &context, &budget, &mut lab),
            if stopped {
                Reason::Unauthorized
            } else {
                Reason::ReviewBlocked
            },
        );
        if stopped {
            assert_eq!(
                budget.check().unwrap_err().code(),
                "controller_effect_budget"
            );
        } else {
            budget.check().unwrap();
        }
        assert_eq!(lab.state(), ("fresh", false, 0));
    }
}

#[test]
fn consume_lab_generation_mismatch_refuses_before_begin() {
    let (mut f, _) = fixture(None);
    let r = consume(&f, "a", "lab-generation", f.revision());
    let (grant, _) = authority(&f, &r, 240010);
    let dir = root();
    let host = resources(dir.path());
    let budget = unit();
    let clock = Clock(Rc::new(Cell::new(10)));
    let context = f
        .d
        .f
        .engine
        .controller_semantic_context(&r, SemanticAuthorization::Consume(&grant), &clock, &budget)
        .unwrap();
    let mut lab = lab(host, &f, &r, &budget, 2);
    let out = prepare(&mut f, &r, &grant, &context, &budget, &mut lab).unwrap();
    code(out.lab_result, "lab_view_binding");
    assert_eq!(lab.state(), ("fresh", false, 0));
}

struct StopOnView<'b> {
    inner: NativeLab<'b>,
    reached: Cell<bool>,
}
impl ConsumeLaboratory for StopOnView<'_> {
    fn route(&self) -> &LabRoute<'_> {
        self.inner.route()
    }
    fn accept(
        &mut self,
        view: crate::coordination::native::store::PreparedNativePair<'_, '_>,
    ) -> crate::Result<crate::coordination::native::store::pair_preparation_lab::LabRun> {
        self.reached.set(true);
        view.budget().stop_for_controlled_test();
        self.inner.accept(view)
    }
}
#[test]
fn consume_lab_callback_stop_uses_original_budget() {
    let (mut f, _) = fixture(None);
    let r = consume(&f, "a", "lab-stop-callback", f.revision());
    let (grant, _) = authority(&f, &r, 240010);
    let dir = root();
    let host = resources(dir.path());
    let budget = unit();
    let clock = Clock(Rc::new(Cell::new(10)));
    let context = f
        .d
        .f
        .engine
        .controller_semantic_context(&r, SemanticAuthorization::Consume(&grant), &clock, &budget)
        .unwrap();
    let mut lab = StopOnView {
        inner: lab(host, &f, &r, &budget, 1),
        reached: Cell::new(false),
    };
    reason(
        prepare(&mut f, &r, &grant, &context, &budget, &mut lab),
        Reason::ReviewBlocked,
    );
    assert!(lab.reached.get());
    assert_eq!(
        budget.check().unwrap_err().code(),
        "controller_effect_budget"
    );
    assert_eq!(lab.inner.state(), ("fresh", false, 0));
}

#[test]
fn consume_lab_ack_and_cold_data_have_no_other_candidate_route() {
    let (mut f, _) = fixture(None);
    let r = consume(&f, "a", "lab-not-authority", f.revision());
    let (grant, _) = authority(&f, &r, 240010);
    let dir = root();
    let host = resources(dir.path());
    let budget = unit();
    let clock = Clock(Rc::new(Cell::new(10)));
    let context = f
        .d
        .f
        .engine
        .controller_semantic_context(&r, SemanticAuthorization::Consume(&grant), &clock, &budget)
        .unwrap();
    let mut lab = lab(host, &f, &r, &budget, 1);
    let out = prepare(&mut f, &r, &grant, &context, &budget, &mut lab).unwrap();
    check_lab_result(&out, &lab);
    for operation in [
        UnsupportedLabRoute::Apply,
        UnsupportedLabRoute::Replay,
        UnsupportedLabRoute::Grant,
        UnsupportedLabRoute::Projection,
        UnsupportedLabRoute::LinkedHistory,
        UnsupportedLabRoute::Settlement,
        UnsupportedLabRoute::Reporting,
        UnsupportedLabRoute::RawArtifact,
        UnsupportedLabRoute::Restore,
    ] {
        code(
            lab.route().deny_other_candidate_route(operation),
            "lab_preparation_only",
        );
    }
    assert!(f.state().contributions.is_empty());
    assert_eq!(
        context.postcheck(&budget).unwrap_err().code(),
        "controller_semantic_not_fresh_committed"
    );
}

#[test]
fn consume_deliberate_lab_cap_refuses_before_begin() {
    let (mut f, _) = fixture(None);
    let r = consume(&f, "a", "lab-deliberate-small-cap", f.revision());
    let (grant, _) = authority(&f, &r, 240010);
    let dir = root();
    let host = resources(dir.path()).with_payload_limit(64).unwrap();
    // A private LAB selection may restrict, but never enlarge, the kernel bound.
    let bad = root();
    code(
        resources(bad.path()).with_payload_limit(4097),
        "lab_selection_cap",
    );
    let before = source_snapshot(&f);
    let budget = unit();
    let clock = Clock(Rc::new(Cell::new(10)));
    let context = f
        .d
        .f
        .engine
        .controller_semantic_context(&r, SemanticAuthorization::Consume(&grant), &clock, &budget)
        .unwrap();
    let mut lab = lab(host, &f, &r, &budget, 1);
    let charge = lab.model_charge();
    let out = prepare(&mut f, &r, &grant, &context, &budget, &mut lab).unwrap();
    assert!(
        out.audit.stage_bytes.len() <= 4096 && out.audit.confirm_bytes.len() <= 4096,
        "genuine Consume is incompatible with MAX, not just the deliberately small cap"
    );
    assert!(out.audit.stage_bytes.len() > 64 || out.audit.confirm_bytes.len() > 64);
    code(out.lab_result, "lab_payload_unsupported");
    assert_eq!(lab.state(), ("fresh", false, 0));
    assert_eq!(lab.model_charge(), charge);
    assert_eq!(source_snapshot(&f), before);
    budget.check().unwrap();
    eprintln!(
        "NATIVE_CONSUME_PREPARED={}",
        json!({"stage_bytes":out.audit.stage_bytes.len(),"confirm_bytes":out.audit.confirm_bytes.len(),"source_native_apply_success":false})
    );
    eprintln!(
        "NATIVE_LAB_CAPACITY_REFUSAL={}",
        json!({"selected_cap":64,"kernel_max":4096,"code":"lab_payload_unsupported","before_BEGIN":true,"leased":false,"ledger_bytes":0})
    );
}

struct RecordStageStop<'b> {
    inner: NativeLab<'b>,
    audit: RefCell<Option<PairAudit>>,
    failure: Cell<Option<&'static str>>,
}
impl ConsumeLaboratory for RecordStageStop<'_> {
    fn route(&self) -> &LabRoute<'_> {
        self.inner.route()
    }
    fn accept(
        &mut self,
        view: crate::coordination::native::store::PreparedNativePair<'_, '_>,
    ) -> crate::Result<crate::coordination::native::store::pair_preparation_lab::LabRun> {
        let (stage, confirm) = view.sizes();
        assert!(
            stage <= 4096 && confirm <= 4096,
            "post-BEGIN stop requires a compatible genuine Consume, not capacity refusal"
        );
        *self.audit.borrow_mut() = Some(view.audit());
        let result = self.inner.accept(view);
        self.failure.set(result.as_ref().err().map(|e| e.code()));
        result
    }
}

#[test]
fn consume_post_begin_stage_file_sync_stop_uses_original_budget() {
    let (mut f, _) = fixture(None);
    let r = consume(&f, "a", "lab-real-stage-sync-stop", f.revision());
    let (grant, _) = authority(&f, &r, 240010);
    let dir = root();
    let host = resources(dir.path()).stop_after_stage_file_sync();
    let before = source_snapshot(&f);
    let budget = unit();
    let clock = Clock(Rc::new(Cell::new(10)));
    let context = f
        .d
        .f
        .engine
        .controller_semantic_context(&r, SemanticAuthorization::Consume(&grant), &clock, &budget)
        .unwrap();
    let mut lab = RecordStageStop {
        inner: lab(host, &f, &r, &budget, 1),
        audit: RefCell::new(None),
        failure: Cell::new(None),
    };
    let charge = lab.inner.model_charge();
    reason(
        prepare(&mut f, &r, &grant, &context, &budget, &mut lab),
        Reason::ReviewBlocked,
    );
    assert_eq!(lab.failure.get(), Some("controller_effect_budget"));
    assert_eq!(
        budget.check().unwrap_err().code(),
        "controller_effect_budget"
    );
    let proof = lab.inner.original_stop_evidence().unwrap();
    assert!(proof.reached);
    let expected: Vec<_> = [
        "BeginBody",
        "BeginSync",
        "BeginSeal",
        "StageCreate",
        "StageWrite",
        "StageFileSync",
    ]
    .into_iter()
    .flat_map(|s| [format!("{s}:Before"), format!("{s}:After")])
    .collect();
    assert_eq!(proof.edges, expected);
    assert_eq!(proof.ledger_kinds, vec!["BEGIN".to_owned()]);
    assert_eq!(proof.syncs, (1, 1, 0, 0));
    assert!(proof.confirm_absent);
    assert_eq!(proof.cold_pool_hold, 128 * 1024);
    assert_eq!(proof.charged_once, charge);
    assert_eq!(lab.inner.model_charge(), charge);
    let state = lab.inner.state();
    assert_eq!((state.0, state.1), ("unknown", true));
    assert!(state.2 > 0);
    let audit = lab.audit.borrow();
    let audit = audit
        .as_ref()
        .expect("actual prepared native pair must reach the lab");
    assert_eq!(proof.stage_temp, audit.stage_bytes);
    assert_eq!(source_snapshot(&f), before);
    eprintln!(
        "NATIVE_CONSUME_PREPARED={}",
        json!({"stage_ref":audit.stage_ref,"confirm_ref":audit.confirm_ref,"stage_bytes":audit.stage_bytes.len(),"confirm_bytes":audit.confirm_bytes.len(),"source_native_apply_success":false})
    );
    eprintln!(
        "NATIVE_LAB_POST_BEGIN_STOP={}",
        json!({"boundary":"StageFileSync:After","reached":proof.reached,"original_budget_error":lab.failure.get(),"kernel_gate":state.0,"leased":state.1,"ledger_kinds":proof.ledger_kinds,"syncs":[1,1,0,0],"confirm_absent":proof.confirm_absent,"charged_once":charge,"cold_pool_hold":proof.cold_pool_hold})
    );
}
