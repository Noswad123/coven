//! Actual checked services and the real independent witness, not mock receipts.
use super::*;
use crate::coordination::native::{
    ControllerSelectionGeneration, SemanticApproval, SemanticClock, SemanticGeneration,
    SemanticIdentity, SemanticRevocation, SemanticSelectionBinding, SemanticSnapshot,
};
#[cfg(target_os = "linux")]
#[path = "pair_preparation.rs"]
mod pair_preparation;
#[cfg(target_os = "linux")]
mod positive_publication;
#[cfg(unix)]
mod semantic_domain_tests;

struct Clock(Rc<Cell<u64>>);
impl SemanticClock for Clock {
    fn now_unix_ms(&self) -> crate::Result<u64> {
        Ok(self.0.get())
    }
}
#[test]
fn checked_exclude_uses_explicit_authority_interval_without_safe_dependency_window() {
    let (mut f, _) = fixture(None);
    let r = req(
        "explicit-current-exclude",
        f.revision(),
        10,
        Control::Exclude(Exclude {
            assignment_id: "a".into(),
            reason: "explicit exact owner exclusion".into(),
        }),
    );
    let batch = f.d.f.batch.batch_ref.clone();
    let operator = rf("explicit-exclusion-owner");
    let selection =
        f.d.f
            .engine
            .caller()
            .host
            .controller_semantic_selection_snapshot(SemanticSelectionBinding {
                request: &r,
                batch: &batch,
                operator: &operator,
            })
            .unwrap();
    let identity = SemanticIdentity::new();
    let generation = SemanticGeneration::new();
    let approval = SemanticApproval::enroll(&r, &identity, &generation, 10, 20, selection).unwrap();
    let guard = WorkspaceGuard::existing(f.d.f.dir.path(), Duration::ZERO).unwrap();
    let grant = TrustedRunOwner::provision(
        &guard,
        f.d.f.engine.caller(),
        batch,
        operator,
        Box::new(Authority {
            exact: r.clone(),
            identity,
            _generation: generation,
            approval,
        }),
    )
    .unwrap();
    drop(guard);
    let now = Rc::new(Cell::new(10));
    let clock = Clock(now.clone());
    let budget = unit();
    let auth = SemanticAuthorization::Exclude(&grant);
    let context =
        f.d.f
            .engine
            .controller_semantic_context(&r, auth, &clock, &budget)
            .unwrap();
    let report = ControllerJournal(&f.d.disk)
        .mutate(&mut f.d.f.engine, &budget, |engine, io| {
            engine.controller_service_current_with(&r, auth, &context, &budget, io)
        })
        .unwrap();
    assert_eq!(report.receipt.outcome, Outcome::Recorded);
    context.postcheck(&budget).unwrap();
    now.set(21);
    assert_eq!(
        context.postcheck(&budget).unwrap_err().code(),
        "controller_semantic_approval_expired"
    );
    let history = store::load(f.d.f.engine.caller()).unwrap();
    assert!(
        history.entries[&r.request_id]
            .stage
            .record
            .as_ref()
            .unwrap()
            .payload
            .get("valid_until_unix_ms")
            .is_none()
    );
    assert_eq!(history.state.exclusions.len(), 1);
}
struct Authority {
    exact: Request,
    identity: SemanticIdentity,
    _generation: SemanticGeneration,
    approval: SemanticApproval,
}
impl SemanticAuthority for Authority {
    fn authorize(&self, r: &Request) -> crate::Result<()> {
        require(r == &self.exact, "semantic_test_exact_request")
    }
    fn controller_identity(&self) -> crate::Result<&SemanticIdentity> {
        Ok(&self.identity)
    }
    fn controller_snapshot(&self, r: &Request) -> crate::Result<SemanticSnapshot> {
        self.authorize(r)?;
        self.approval.snapshot(r)
    }
}
struct Registry {
    epoch: ControllerSelectionGeneration,
    base: Box<dyn CoordinationHost>,
    on_source: RefCell<Option<Box<dyn FnOnce()>>>,
    foreign: Option<(Request, ExactRef, ExactRef)>,
}
// Deliberately does not enroll/forward a semantic selection scope.
struct LegacySelectionHost(Box<dyn CoordinationHost>);
impl CoordinationHost for LegacySelectionHost {
    fn authorize_control(&self, r: &Request, c: &Control) -> crate::Result<()> {
        self.0.authorize_control(r, c)
    }
    fn authorize_read(&self, a: &str) -> crate::Result<()> {
        self.0.authorize_read(a)
    }
    fn profile(&self, r: &ExactRef) -> crate::Result<&NativeProfile> {
        self.0.profile(r)
    }
    fn sources(&self, who: &Caller, revision: u64, now: u64) -> crate::Result<SelectedSources<'_>> {
        self.0.sources(who, revision, now)
    }
}
impl CoordinationHost for Registry {
    fn controller_semantic_selection_snapshot(
        &self,
        b: SemanticSelectionBinding<'_>,
    ) -> crate::Result<crate::coordination::native::ControllerSelectionSnapshot> {
        self.epoch
            .capture_semantic(if let Some((request, batch, operator)) = &self.foreign {
                SemanticSelectionBinding {
                    request,
                    batch,
                    operator,
                }
            } else {
                b
            })
    }
    fn controller_retire_semantic_selection(&self) {
        self.epoch.invalidate();
        self.base.controller_retire_semantic_selection();
    }
    fn authorize_control(&self, r: &Request, c: &Control) -> crate::Result<()> {
        self.base.authorize_control(r, c)
    }
    fn authorize_read(&self, a: &str) -> crate::Result<()> {
        self.base.authorize_read(a)
    }
    fn profile(&self, r: &ExactRef) -> crate::Result<&NativeProfile> {
        self.base.profile(r)
    }
    fn sources(&self, who: &Caller, revision: u64, now: u64) -> crate::Result<SelectedSources<'_>> {
        let source = self.base.sources(who, revision, now)?;
        if let Some(action) = self.on_source.borrow_mut().take() {
            action();
        }
        Ok(source)
    }
}
fn fixture(
    on_source: Option<Box<dyn FnOnce()>>,
) -> (
    Flow,
    crate::coordination::native::ControllerSelectionRevocation,
) {
    let mut f = Flow::new();
    f.d.initialize();
    for name in ["c", "a", "b"] {
        f.declare(name);
    }
    f.reserve("c");
    for name in ["a", "b"] {
        f.reserve(name);
        f.admit(name);
    }
    let placeholder = NativeCoordination::provision(dummy_caller(&f.d));
    let mut caller = std::mem::replace(&mut f.d.f.engine, placeholder).into_caller();
    let epoch = ControllerSelectionGeneration::new();
    let revoke = epoch.revocation();
    caller.host.map_inner(|base| {
        Box::new(Registry {
            epoch,
            base,
            on_source: RefCell::new(on_source),
            foreign: None,
        })
    });
    f.d.f.engine = NativeCoordination::provision(caller);
    (f, revoke)
}
#[test]
fn checked_positive_review_and_human_keep_original_supporting_pass_window() {
    let mut f = Flow::complete();
    let operator = rf("explicit-current-independent-review");
    let review = f.review_request("current-pass-original-window", ReviewDecision::Pass, 10);
    let identity = SemanticIdentity::new();
    let generation = SemanticGeneration::new();
    let batch = f.d.f.batch.batch_ref.clone();
    let selection =
        f.d.f
            .engine
            .caller()
            .host
            .controller_semantic_selection_snapshot(SemanticSelectionBinding {
                request: &review,
                batch: &batch,
                operator: &operator,
            })
            .unwrap();
    let approval =
        SemanticApproval::enroll(&review, &identity, &generation, 10, 400000, selection).unwrap();
    let guard = WorkspaceGuard::existing(f.d.f.dir.path(), Duration::ZERO).unwrap();
    let grant = TrustedIndependentReview::provision(
        &guard,
        f.d.f.engine.caller(),
        batch.clone(),
        operator,
        Box::new(Authority {
            exact: review.clone(),
            identity,
            _generation: generation,
            approval,
        }),
    )
    .unwrap();
    drop(guard);
    let now = Rc::new(Cell::new(10));
    let clock = Clock(now.clone());
    let budget = unit();
    let auth = SemanticAuthorization::Verify(&grant);
    let context =
        f.d.f
            .engine
            .controller_semantic_context(&review, auth, &clock, &budget)
            .unwrap();
    let pass = ControllerJournal(&f.d.disk)
        .mutate(&mut f.d.f.engine, &budget, |engine, io| {
            engine.controller_service_current_with(&review, auth, &context, &budget, io)
        })
        .unwrap();
    context.postcheck(&budget).unwrap();
    let history = store::load(f.d.f.engine.caller()).unwrap();
    let original: DecisionRecord = serde_json::from_value(
        history.entries[&review.request_id]
            .stage
            .record
            .as_ref()
            .unwrap()
            .payload
            .clone(),
    )
    .unwrap();
    let until = original.valid_until_unix_ms.unwrap();
    assert!(until < 400000);
    let human = f.human_request(
        "current-human-old-support",
        HumanDecision::Accept,
        pass.receipt.record_ref,
        10,
    );
    let operator = rf("explicit-current-human");
    let identity = SemanticIdentity::new();
    let generation = SemanticGeneration::new();
    let selection =
        f.d.f
            .engine
            .caller()
            .host
            .controller_semantic_selection_snapshot(SemanticSelectionBinding {
                request: &human,
                batch: &batch,
                operator: &operator,
            })
            .unwrap();
    let approval =
        SemanticApproval::enroll(&human, &identity, &generation, 10, 400000, selection).unwrap();
    let guard = WorkspaceGuard::existing(f.d.f.dir.path(), Duration::ZERO).unwrap();
    let grant = TrustedHumanDecision::provision(
        &guard,
        f.d.f.engine.caller(),
        batch,
        operator,
        Box::new(Authority {
            exact: human.clone(),
            identity,
            _generation: generation,
            approval,
        }),
    )
    .unwrap();
    drop(guard);
    now.set(until + 1);
    let budget = unit();
    let auth = SemanticAuthorization::Human(&grant);
    let context =
        f.d.f
            .engine
            .controller_semantic_context(&human, auth, &clock, &budget)
            .unwrap();
    let error = ControllerJournal(&f.d.disk)
        .mutate(&mut f.d.f.engine, &budget, |engine, io| {
            engine.controller_service_current_with(&human, auth, &context, &budget, io)
        })
        .unwrap_err();
    assert_eq!(error.reason, Reason::ReviewBlocked);
    assert_eq!(
        context.postcheck(&budget).unwrap_err().code(),
        "controller_semantic_record_expired"
    );
    let history = store::load(f.d.f.engine.caller()).unwrap();
    assert!(!history.entries.contains_key(&human.request_id));
    let retained: DecisionRecord = serde_json::from_value(
        history.entries[&review.request_id]
            .stage
            .record
            .as_ref()
            .unwrap()
            .payload
            .clone(),
    )
    .unwrap();
    assert_eq!(retained, original);
}
fn consume(f: &Flow, name: &str, key: &str, revision: u64) -> Request {
    let b = service::binding(&f.state(), &who(name)).unwrap();
    req(
        key,
        revision,
        10,
        Control::Consume(Consume {
            caller: b.caller,
            assignment_revision: b.assignment_revision,
            seal_ref: b.seal_ref,
            result_artifact_ref: b.result_artifact_ref,
            source_manifest_ref: b.source_manifest_ref,
        }),
    )
}
fn authority(
    f: &Flow,
    r: &Request,
    through: u64,
) -> (TrustedContributionReview, SemanticRevocation) {
    let operator = rf("explicit-current-contribution-review");
    let batch = f.d.f.batch.batch_ref.clone();
    let selection =
        f.d.f
            .engine
            .caller()
            .host
            .controller_semantic_selection_snapshot(SemanticSelectionBinding {
                request: r,
                batch: &batch,
                operator: &operator,
            })
            .unwrap();
    let identity = SemanticIdentity::new();
    let generation = SemanticGeneration::new();
    let revoke = generation.revocation();
    let approval =
        SemanticApproval::enroll(r, &identity, &generation, 10, through, selection).unwrap();
    let guard = WorkspaceGuard::existing(f.d.f.dir.path(), Duration::ZERO).unwrap();
    let grant = TrustedContributionReview::provision(
        &guard,
        f.d.f.engine.caller(),
        batch,
        operator,
        Box::new(Authority {
            exact: r.clone(),
            identity,
            _generation: generation,
            approval,
        }),
    )
    .unwrap();
    (grant, revoke)
}
fn unit() -> crate::coordination::native::EffectBudget {
    crate::coordination::native::EffectBudget::new(
        std::time::Instant::now() + Duration::from_secs(3),
        Arc::new(AtomicBool::new(false)),
    )
    .unwrap()
}
struct RetiringDomainClock {
    owner:
        RefCell<Option<crate::coordination::native::authority_domain::TrustedBootstrapSelection>>,
    samples: Cell<usize>,
}
impl SemanticClock for RetiringDomainClock {
    fn now_unix_ms(&self) -> crate::Result<u64> {
        self.samples.set(self.samples.get() + 1);
        // The enrolled clock retires before changing selected-owner lifetime.
        drop(self.owner.borrow_mut().take());
        Ok(10)
    }
}
#[test]
fn checked_semantic_enrolled_clock_retires_domain_before_final_sample_and_no_io_follows() {
    let (mut f, _) = fixture(None);
    let request = consume(&f, "a", "domain-clock-retirement", f.revision());
    let (grant, _) = authority(&f, &request, 20);
    let auth = SemanticAuthorization::Consume(&grant);
    let clock = RetiringDomainClock {
        owner: RefCell::new(None),
        samples: Cell::new(0),
    };
    let budget = unit();
    let context =
        f.d.f
            .engine
            .controller_semantic_context(&request, auth, &clock, &budget)
            .unwrap();
    *clock.owner.borrow_mut() = Some(f.d.f.selected_domain);
    assert_eq!(
        context.check(&budget).unwrap_err().code(),
        "scope_guard_retired"
    );
    let samples = clock.samples.get();
    let io = crate::coordination::native::tests::controller_support::DomainCountIo(Cell::new(0));
    assert_eq!(
        f.d.f
            .engine
            .controller_service_current_with(&request, auth, &context, &budget, &io)
            .unwrap_err()
            .reason,
        Reason::Unauthorized
    );
    assert_eq!(clock.samples.get(), samples);
    assert_eq!(io.0.get(), 0);
    assert_eq!(
        auth.authorize(&request, f.d.f.engine.caller())
            .unwrap_err()
            .code(),
        "scope_guard_retired"
    );
}
struct SyncAction<'a, I> {
    inner: &'a I,
    action: RefCell<Option<Box<dyn FnOnce()>>>,
    seen: Cell<usize>,
}
impl<I: EvidenceIo> EvidenceIo for SyncAction<'_, I> {
    fn temporary(&self, p: &Path) -> std::io::Result<tempfile::NamedTempFile> {
        self.inner.temporary(p)
    }
    fn write(&self, f: &mut File, b: &[u8]) -> std::io::Result<()> {
        self.inner.write(f, b)
    }
    fn sync_file(&self, f: &File) -> std::io::Result<()> {
        self.inner.sync_file(f)?;
        self.seen.set(self.seen.get() + 1);
        if let Some(action) = self.action.borrow_mut().take() {
            action();
        }
        Ok(())
    }
    fn link(&self, a: &Path, b: &Path) -> std::io::Result<()> {
        self.inner.link(a, b)
    }
    fn sync_dir(&self, p: &Path) -> std::io::Result<()> {
        self.inner.sync_dir(p)
    }
    fn cleanup(&self, t: tempfile::NamedTempFile) -> std::io::Result<()> {
        self.inner.cleanup(t)
    }
    fn open_for_sync(&self, p: &Path) -> std::io::Result<File> {
        self.inner.open_for_sync(p)
    }
    fn regular_for_sync(&self, f: &File) -> std::io::Result<bool> {
        self.inner.regular_for_sync(f)
    }
    fn mkdir(&self, p: &Path) -> std::io::Result<()> {
        self.inner.mkdir(p)
    }
}

#[test]
fn checked_semantic_two_real_consumes_freeze_cas_and_single_use_contexts() {
    let (mut f, _) = fixture(None);
    let revision = f.revision();
    let first = consume(&f, "a", "current-consume-a", revision);
    let second = consume(&f, "b", "current-consume-b", revision + 2);
    let (a, _) = authority(&f, &first, 240010);
    let (b, _) = authority(&f, &second, 240010);
    let clock = Clock(Rc::new(Cell::new(10)));
    let original = encode(&second).unwrap();
    for (request, grant) in [(&first, &a), (&second, &b)] {
        let budget = unit();
        let auth = SemanticAuthorization::Consume(grant);
        let context =
            f.d.f
                .engine
                .controller_semantic_context(request, auth, &clock, &budget)
                .unwrap();
        let report = ControllerJournal(&f.d.disk)
            .mutate(&mut f.d.f.engine, &budget, |engine, io| {
                engine.controller_service_current_with(request, auth, &context, &budget, io)
            })
            .unwrap();
        context.postcheck(&budget).unwrap();
        assert_eq!(
            context.postcheck(&unit()).unwrap_err().code(),
            "controller_semantic_renewed_unit",
            "post-witness checking must not open a replacement unit"
        );
        assert_eq!(report.durability, Durability::Committed);
        assert_eq!(report.receipt.outcome, Outcome::Recorded);
        assert_eq!(
            f.d.f
                .engine
                .controller_service_current(request, auth, &context, &budget)
                .unwrap_err()
                .reason,
            Reason::Unauthorized
        );
    }
    assert_eq!(encode(&second).unwrap(), original);
    assert_eq!(f.state().contributions.len(), 2);
    // A new context can reconcile exact data but cannot turn replay into fresh controller continuation.
    let budget = unit();
    let auth = SemanticAuthorization::Consume(&a);
    let context =
        f.d.f
            .engine
            .controller_semantic_context(&first, auth, &clock, &budget)
            .unwrap();
    assert!(
        ControllerJournal(&f.d.disk)
            .mutate(&mut f.d.f.engine, &budget, |engine, io| engine
                .controller_service_current_with(
                    &first, auth, &context, &budget, io
                ))
            .is_err()
    );
    assert_eq!(
        context.postcheck(&budget).unwrap_err().code(),
        "controller_semantic_not_fresh_committed"
    );
}
#[test]
fn checked_semantic_source_callbacks_and_real_sync_cannot_renew_windows_or_selection() {
    for scenario in [
        "approval_callback",
        "selection_callback",
        "approval_sync",
        "record_sync",
        "selection_sync",
    ] {
        let now = Rc::new(Cell::new(10));
        let selection_slot = Rc::new(RefCell::new(
            None::<Rc<crate::coordination::native::ControllerSelectionRevocation>>,
        ));
        let on_source: Option<Box<dyn FnOnce()>> = if scenario == "approval_callback" {
            let now = now.clone();
            Some(Box::new(move || now.set(21)))
        } else if scenario == "selection_callback" {
            let slot = selection_slot.clone();
            Some(Box::new(move || {
                slot.borrow().as_ref().unwrap().invalidate()
            }))
        } else {
            None
        };
        let (mut f, selection_revoke) = fixture(on_source);
        let selection_revoke = Rc::new(selection_revoke);
        *selection_slot.borrow_mut() = Some(selection_revoke.clone());
        let request = consume(&f, "a", "current-window-test", f.revision());
        let (grant, approval_revoke) = authority(
            &f,
            &request,
            if scenario == "record_sync" {
                400000
            } else {
                20
            },
        );
        let clock = Clock(now.clone());
        let budget = unit();
        let auth = SemanticAuthorization::Consume(&grant);
        let context =
            f.d.f
                .engine
                .controller_semantic_context(&request, auth, &clock, &budget)
                .unwrap();
        let before = f.revision();
        let action: Box<dyn FnOnce()> = match scenario {
            "approval_sync" => Box::new(move || approval_revoke.invalidate()),
            "record_sync" => Box::new(move || now.set(240011)),
            "selection_sync" => Box::new(move || selection_revoke.invalidate()),
            _ => Box::new(|| {}),
        };
        let seen = Cell::new(0);
        let error = ControllerJournal(&f.d.disk)
            .mutate(&mut f.d.f.engine, &budget, |engine, io| {
                let wrapped = SyncAction {
                    inner: io,
                    action: RefCell::new(Some(action)),
                    seen: Cell::new(0),
                };
                let result = engine
                    .controller_service_current_with(&request, auth, &context, &budget, &wrapped);
                seen.set(wrapped.seen.get());
                result
            })
            .unwrap_err();
        assert_eq!(
            error.reason,
            if matches!(scenario, "approval_callback" | "selection_callback") {
                Reason::ReviewBlocked
            } else {
                Reason::StorageUncertain
            },
            "{scenario}"
        );
        assert_eq!(
            seen.get(),
            usize::from(!matches!(
                scenario,
                "approval_callback" | "selection_callback"
            )),
            "must reach the named actual callback: {scenario}"
        );
        assert_eq!(f.state().contributions.len(), 0);
        assert_eq!(f.revision(), before);
        assert!(context.postcheck(&budget).is_err());
    }
}
#[test]
fn checked_semantic_post_witness_expiry_retains_committed_facts_and_denies_continuation() {
    let (mut f, _) = fixture(None);
    let r = consume(&f, "a", "post-witness-expiry", f.revision());
    let (grant, _) = authority(&f, &r, 20);
    let now = Rc::new(Cell::new(10));
    let clock = Clock(now.clone());
    let budget = unit();
    let auth = SemanticAuthorization::Consume(&grant);
    let context =
        f.d.f
            .engine
            .controller_semantic_context(&r, auth, &clock, &budget)
            .unwrap();
    let report = ControllerJournal(&f.d.disk)
        .mutate(&mut f.d.f.engine, &budget, |engine, io| {
            engine.controller_service_current_with(&r, auth, &context, &budget, io)
        })
        .unwrap();
    assert_eq!(report.durability, Durability::Committed);
    now.set(21);
    assert_eq!(
        context.postcheck(&budget).unwrap_err().code(),
        "controller_semantic_approval_expired"
    );
    let history = store::load(f.d.f.engine.caller()).unwrap();
    assert!(history.entries[&r.request_id].confirmed);
    assert_eq!(history.state.contributions.len(), 1);
    assert!(!history.entries.contains_key("second-not-issued"));
}

#[test]
fn checked_semantic_actual_final_witness_budget_approval_expiry_or_revocation_denies_second() {
    use crate::team_controller::CoordinationPort;
    for revoke in [false, true] {
        let (mut f, _) = fixture(None);
        let revision = f.revision();
        let first = consume(&f, "a", "final-witness-first", revision);
        let second = consume(&f, "b", "final-witness-second", revision + 2);
        let (a, approval_revoke) = authority(&f, &first, 20);
        let (b, _) = authority(&f, &second, 20);
        let now = Rc::new(Cell::new(10));
        let clock = Clock(now.clone());
        let reached = Rc::new(Cell::new(false));
        let cut = reached.clone();
        let before = f.d.disk.evidence().unwrap();
        let frames = before["frames"].as_array().unwrap().len();
        let _scope = f.d.disk.backend.action_at_save(11, move |snapshot| {
            assert_eq!(snapshot["frames"].as_array().unwrap().len(), frames + 2);
            assert_ne!(snapshot["budget"], before["budget"]);
            assert!(snapshot["temps"].as_array().unwrap().is_empty());
            assert!(snapshot["unpublished_holds"].as_array().unwrap().is_empty());
            cut.set(true);
            if revoke {
                approval_revoke.invalidate();
            } else {
                now.set(21);
            }
        });
        let mut calls = 0;
        for (request, grant) in [(&first, &a), (&second, &b)] {
            calls += 1;
            if ControllerJournal(&f.d.disk)
                .service_current(
                    &mut f.d.f.engine,
                    request,
                    SemanticAuthorization::Consume(grant),
                    &clock,
                    &unit(),
                )
                .is_err()
            {
                break;
            }
        }
        assert!(reached.get(), "must hit actual final witness budget save");
        assert_eq!(calls, 1);
        let history = store::load(f.d.f.engine.caller()).unwrap();
        assert!(history.entries[&first.request_id].confirmed);
        assert_eq!(
            history.entries[&first.request_id]
                .stage
                .receipt
                .as_ref()
                .unwrap()
                .outcome,
            Outcome::Recorded
        );
        assert_eq!(history.state.contributions.len(), 1);
        assert!(!history.entries.contains_key(&second.request_id));
    }
}
#[test]
fn unsupported_checked_authority_is_default_deny_but_ordinary_service_stays_legacy() {
    let (mut f, _) = fixture(None);
    let r = consume(&f, "a", "legacy-compatible", f.revision());
    let guard = WorkspaceGuard::existing(f.d.f.dir.path(), Duration::ZERO).unwrap();
    let grant = TrustedContributionReview::provision(
        &guard,
        f.d.f.engine.caller(),
        f.d.f.batch.batch_ref.clone(),
        rf("legacy-review"),
        Box::new(ReviewAuthority(f.allowed.clone())),
    )
    .unwrap();
    drop(guard);
    let clock = Clock(Rc::new(Cell::new(10)));
    let budget = unit();
    assert_eq!(
        f.d.f
            .engine
            .controller_semantic_context(
                &r,
                SemanticAuthorization::Consume(&grant),
                &clock,
                &budget
            )
            .err()
            .unwrap()
            .reason,
        Reason::Unauthorized
    );
    assert_eq!(f.state().contributions.len(), 0);
    assert_eq!(
        f.service(
            &r,
            SemanticAuthorization::Consume(&grant),
            &storage::SystemEvidenceIo
        )
        .unwrap()
        .receipt
        .outcome,
        Outcome::Recorded
    );
    let b = consume(&f, "b", "unsupported-selection-legacy-b", f.revision());
    let (gb, _) = authority(&f, &b, 240010);
    let placeholder = NativeCoordination::provision(dummy_caller(&f.d));
    let mut caller = std::mem::replace(&mut f.d.f.engine, placeholder).into_caller();
    caller
        .host
        .map_inner(|base| Box::new(LegacySelectionHost(base)));
    f.d.f.engine = NativeCoordination::provision(caller);
    let budget = unit();
    assert_eq!(
        f.d.f
            .engine
            .controller_semantic_context(&b, SemanticAuthorization::Consume(&gb), &clock, &budget)
            .err()
            .unwrap()
            .reason,
        Reason::Unauthorized
    );
    assert_eq!(f.state().contributions.len(), 1);
    assert_eq!(
        f.service(
            &b,
            SemanticAuthorization::Consume(&gb),
            &storage::SystemEvidenceIo
        )
        .unwrap()
        .receipt
        .outcome,
        Outcome::Recorded
    );
}
#[test]
fn checked_semantic_frozen_second_cas_refuses_without_rebinding_or_retry() {
    let (mut f, _) = fixture(None);
    let revision = f.revision();
    let a = consume(&f, "a", "cas-a", revision);
    let b = consume(&f, "b", "cas-b", revision + 2);
    let frozen = encode(&b).unwrap();
    let (ga, _) = authority(&f, &a, 240010);
    let (gb, _) = authority(&f, &b, 240010);
    let clock = Clock(Rc::new(Cell::new(10)));
    let first = unit();
    let auth = SemanticAuthorization::Consume(&ga);
    let context =
        f.d.f
            .engine
            .controller_semantic_context(&a, auth, &clock, &first)
            .unwrap();
    ControllerJournal(&f.d.disk)
        .mutate(&mut f.d.f.engine, &first, |engine, io| {
            engine.controller_service_current_with(&a, auth, &context, &first, io)
        })
        .unwrap();
    context.postcheck(&first).unwrap();
    assert_eq!(
        f.apply(
            "explicit-intervening-metadata",
            Control::MarkUnknown(MarkUnknown {
                caller: who("c"),
                assignment_revision: 1,
                reason: UnknownReason::NativeUnknown
            }),
            10
        )
        .receipt
        .outcome,
        Outcome::Recorded
    );
    let second = unit();
    let auth = SemanticAuthorization::Consume(&gb);
    let context =
        f.d.f
            .engine
            .controller_semantic_context(&b, auth, &clock, &second)
            .unwrap();
    let error = ControllerJournal(&f.d.disk)
        .mutate(&mut f.d.f.engine, &second, |engine, io| {
            engine.controller_service_current_with(&b, auth, &context, &second, io)
        })
        .unwrap_err();
    assert_eq!(error.reason, Reason::RevisionConflict);
    assert_eq!(encode(&b).unwrap(), frozen);
    let history = store::load(f.d.f.engine.caller()).unwrap();
    assert_eq!(history.state.contributions.len(), 1);
    assert!(!history.entries.contains_key(&b.request_id));
}
#[test]
fn checked_semantic_rejected_decision_is_retained_but_never_current_continuation() {
    let (mut f, _) = fixture(None);
    let mut r = consume(&f, "a", "rejected-current", f.revision());
    if let Control::Consume(p) = &mut r.control {
        p.result_artifact_ref = rf("not-the-named-result");
    }
    let (grant, _) = authority(&f, &r, 240010);
    let clock = Clock(Rc::new(Cell::new(10)));
    let budget = unit();
    let auth = SemanticAuthorization::Consume(&grant);
    let context =
        f.d.f
            .engine
            .controller_semantic_context(&r, auth, &clock, &budget)
            .unwrap();
    assert_eq!(
        ControllerJournal(&f.d.disk)
            .mutate(&mut f.d.f.engine, &budget, |engine, io| engine
                .controller_service_current_with(
                    &r, auth, &context, &budget, io
                ))
            .unwrap_err()
            .reason,
        Reason::ReviewBlocked
    );
    let history = store::load(f.d.f.engine.caller()).unwrap();
    assert!(history.entries[&r.request_id].confirmed);
    assert_eq!(
        history.entries[&r.request_id]
            .stage
            .receipt
            .as_ref()
            .unwrap()
            .outcome,
        Outcome::Rejected
    );
    assert_eq!(history.state.contributions.len(), 0);
    assert!(context.postcheck(&budget).is_err());
}

struct ObservedAuthority {
    inner: Authority,
    calls: Rc<Cell<usize>>,
}
impl SemanticAuthority for ObservedAuthority {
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

#[test]
fn checked_semantic_foreign_selection_tuple_refuses_before_authority_callbacks_or_publication() {
    for field in ["request", "batch", "operator"] {
        let (mut f, _) = fixture(None);
        let r = consume(&f, "a", "foreign-selection", f.revision());
        let batch = f.d.f.batch.batch_ref.clone();
        let operator = rf("expected-selection-operator");
        let mut foreign = (r.clone(), batch.clone(), operator.clone());
        match field {
            "request" => foreign.0.request_id = "foreign-request".into(),
            "batch" => foreign.1 = rf("foreign-batch"),
            _ => foreign.2 = rf("foreign-operator"),
        }
        let placeholder = NativeCoordination::provision(dummy_caller(&f.d));
        let mut caller = std::mem::replace(&mut f.d.f.engine, placeholder).into_caller();
        caller.host.map_inner(|base| {
            Box::new(Registry {
                epoch: ControllerSelectionGeneration::new(),
                base,
                on_source: RefCell::new(None),
                foreign: Some(foreign),
            })
        });
        f.d.f.engine = NativeCoordination::provision(caller);
        // Both retained approval and current host return the SAME live foreign
        // tuple. Agreement must not replace the expected grant/request binding.
        let selection =
            f.d.f
                .engine
                .caller()
                .host
                .controller_semantic_selection_snapshot(SemanticSelectionBinding {
                    request: &r,
                    batch: &batch,
                    operator: &operator,
                })
                .unwrap();
        let identity = SemanticIdentity::new();
        let generation = SemanticGeneration::new();
        let approval =
            SemanticApproval::enroll(&r, &identity, &generation, 10, 20, selection).unwrap();
        let calls = Rc::new(Cell::new(0));
        let guard = WorkspaceGuard::existing(f.d.f.dir.path(), Duration::ZERO).unwrap();
        let grant = TrustedContributionReview::provision(
            &guard,
            f.d.f.engine.caller(),
            batch,
            operator,
            Box::new(ObservedAuthority {
                inner: Authority {
                    exact: r.clone(),
                    identity,
                    _generation: generation,
                    approval,
                },
                calls: calls.clone(),
            }),
        )
        .unwrap();
        drop(guard);
        let before = f.d.disk.evidence().unwrap();
        let clock = Clock(Rc::new(Cell::new(10)));
        assert!(
            f.d.f
                .engine
                .controller_semantic_context(
                    &r,
                    SemanticAuthorization::Consume(&grant),
                    &clock,
                    &unit()
                )
                .is_err(),
            "{field}"
        );
        assert_eq!(
            calls.get(),
            0,
            "must pin before ALL authority callbacks: {field}"
        );
        assert_eq!(f.d.disk.evidence().unwrap(), before);
        assert!(
            !store::load(f.d.f.engine.caller())
                .unwrap()
                .entries
                .contains_key(&r.request_id)
        );
    }
}

struct SubstitutingAuthority {
    original: Authority,
    replacement: SemanticApproval,
    replacement_identity: SemanticIdentity,
    same_issuer: bool,
    switched: Rc<Cell<bool>>,
}
impl SemanticAuthority for SubstitutingAuthority {
    fn authorize(&self, r: &Request) -> crate::Result<()> {
        self.original.authorize(r)
    }
    fn controller_identity(&self) -> crate::Result<&SemanticIdentity> {
        Ok(if self.switched.get() && !self.same_issuer {
            &self.replacement_identity
        } else {
            &self.original.identity
        })
    }
    fn controller_snapshot(&self, r: &Request) -> crate::Result<SemanticSnapshot> {
        if self.switched.get() {
            self.replacement.snapshot(r)
        } else {
            self.original.approval.snapshot(r)
        }
    }
}

#[test]
fn checked_semantic_issuer_or_original_window_substitution_refuses_before_publication() {
    for field in ["issuer", "from", "through"] {
        let (mut f, _) = fixture(None);
        let r = consume(&f, "a", "substituted-approval", f.revision());
        let batch = f.d.f.batch.batch_ref.clone();
        let operator = rf("substitution-review");
        let selection = || {
            f.d.f
                .engine
                .caller()
                .host
                .controller_semantic_selection_snapshot(SemanticSelectionBinding {
                    request: &r,
                    batch: &batch,
                    operator: &operator,
                })
                .unwrap()
        };
        let identity = SemanticIdentity::new();
        let replacement_identity = SemanticIdentity::new();
        let generation = SemanticGeneration::new();
        let approval =
            SemanticApproval::enroll(&r, &identity, &generation, 10, 20, selection()).unwrap();
        let replacement = SemanticApproval::enroll(
            &r,
            if field == "issuer" {
                &replacement_identity
            } else {
                &identity
            },
            &generation,
            if field == "from" { 9 } else { 10 },
            if field == "through" { 21 } else { 20 },
            selection(),
        )
        .unwrap();
        let switched = Rc::new(Cell::new(false));
        let guard = WorkspaceGuard::existing(f.d.f.dir.path(), Duration::ZERO).unwrap();
        let grant = TrustedContributionReview::provision(
            &guard,
            f.d.f.engine.caller(),
            batch,
            operator,
            Box::new(SubstitutingAuthority {
                original: Authority {
                    exact: r.clone(),
                    identity,
                    _generation: generation,
                    approval,
                },
                replacement,
                replacement_identity,
                same_issuer: field != "issuer",
                switched: switched.clone(),
            }),
        )
        .unwrap();
        drop(guard);
        let clock = Clock(Rc::new(Cell::new(10)));
        let budget = unit();
        let auth = SemanticAuthorization::Consume(&grant);
        let context =
            f.d.f
                .engine
                .controller_semantic_context(&r, auth, &clock, &budget)
                .unwrap();
        let before = f.d.disk.evidence().unwrap();
        switched.set(true);
        assert!(
            ControllerJournal(&f.d.disk)
                .mutate(&mut f.d.f.engine, &budget, |engine, io| {
                    engine.controller_service_current_with(&r, auth, &context, &budget, io)
                })
                .is_err(),
            "{field}"
        );
        assert_eq!(f.d.disk.evidence().unwrap(), before, "{field}");
        assert!(
            !store::load(f.d.f.engine.caller())
                .unwrap()
                .entries
                .contains_key(&r.request_id)
        );
    }
}

#[test]
fn checked_semantic_clock_regression_including_after_failed_expiry_never_revives_context() {
    for expired_first in [false, true] {
        let (mut f, _) = fixture(None);
        let r = consume(&f, "a", "clock-regression", f.revision());
        let (grant, _) = authority(&f, &r, 20);
        let now = Rc::new(Cell::new(10));
        let clock = Clock(now.clone());
        let budget = unit();
        let auth = SemanticAuthorization::Consume(&grant);
        let context =
            f.d.f
                .engine
                .controller_semantic_context(&r, auth, &clock, &budget)
                .unwrap();
        if expired_first {
            now.set(21);
            assert_eq!(
                context.postcheck(&budget).unwrap_err().code(),
                "controller_semantic_approval_expired"
            );
        }
        now.set(if expired_first { 10 } else { 9 });
        assert_eq!(
            context.postcheck(&budget).unwrap_err().code(),
            "controller_semantic_clock_regression"
        );
        let before = f.d.disk.evidence().unwrap();
        assert!(
            ControllerJournal(&f.d.disk)
                .mutate(&mut f.d.f.engine, &budget, |engine, io| {
                    engine.controller_service_current_with(&r, auth, &context, &budget, io)
                })
                .is_err()
        );
        assert_eq!(f.d.disk.evidence().unwrap(), before);
        assert!(
            !store::load(f.d.f.engine.caller())
                .unwrap()
                .entries
                .contains_key(&r.request_id)
        );
    }
}
