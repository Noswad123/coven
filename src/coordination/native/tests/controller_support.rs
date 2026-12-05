//! Actual ARC-0033 profile and ARC-0035 selection, with a private consent issuer.
//! These tests establish snapshot mechanics, not an execution/evidence permit.
use super::*;
use crate::coordination::native::{
    ConsentBinding, ConsentGeneration, ConsentIdentity, ConsentSnapshot, EffectBudget,
};

struct Consent {
    identity: ConsentIdentity,
    request: serde_json::Value,
    generation: ConsentGeneration,
    calls: Cell<usize>,
    invalidate_inside: Cell<bool>,
}
impl AdmissionConsent for Consent {
    fn controller_identity(&self) -> crate::Result<&ConsentIdentity> {
        Ok(&self.identity)
    }
    fn authorize(
        &self,
        p: &NativeProfile,
        r: &serde_json::Value,
        revision: u64,
        s: &Selection,
        now: u64,
    ) -> crate::Result<()> {
        self.calls.set(self.calls.get() + 1);
        require(
            *r == self.request
                && revision == 1
                && r["payload"]["context_sha256"] == s.context_ref.sha256
                && p.selected_request("admit", "admit-a") == Some(r)
                && (10..20).contains(&now),
            "controlled_consent_denied",
        )?;
        if self.invalidate_inside.get() {
            self.generation.invalidate();
        }
        Ok(())
    }
    fn controller_snapshot(
        &self,
        p: &NativeProfile,
        r: &serde_json::Value,
        revision: u64,
        s: &Selection,
        now: u64,
    ) -> crate::Result<ConsentSnapshot> {
        ConsentSnapshot::capture(
            self,
            ConsentBinding {
                profile: p,
                request: r,
                revision,
                selection: s,
                checked_at: now,
            },
            10,
            20,
            &self.generation,
        )
    }
}
fn profile(f: &Fixture) -> (NativeProfile, Selection, serde_json::Value) {
    let Control::DeclareSlot(declaration) = f.declare("a", 2, 10).control else {
        unreachable!()
    };
    let selection = declaration.selection.unwrap();
    let original = f
        .engine
        .caller()
        .host
        .profile(&f.pins[0].profile_ref)
        .unwrap();
    let selected = f.engine.caller().host.sources(&who("a"), 1, 10).unwrap();
    let vectors: serde_json::Value =
        serde_json::from_str(include_str!("../../pilot-contract-v1-vectors.json")).unwrap();
    let mut admit = vectors["chain"]["admit_request"].clone();
    admit["caller"] = json!(who("a"));
    admit["request_id"] = json!("admit-a");
    admit["payload"]["assignment_revision"] = json!(1);
    admit["payload"]["context_utf8"] = selected.resolved.packet()["context_utf8"].clone();
    admit["payload"]["context_sha256"] = json!(selection.context_ref.sha256);
    admit["payload"]["inputs"] = selected.resolved.packet()["inputs"].clone();
    admit["payload"]["inputs_sha256"] = json!(selection.inputs_ref.sha256);
    admit["payload"]["policy"]["read_roots"] = selected.resolved.manifest()["roots"].clone();
    admit["payload"]["policy"]["tools"] = json!(["read_file"]);
    let data = original.data().clone();
    let store = original.store_binding().clone();
    let executables = ["coven", "djinn"].map(|name| {
        let file = File::open(f.dir.path().join(format!("{name}-a"))).unwrap();
        SelectedExecutable {
            identity: identity(&file).unwrap(),
            file,
            source_ref: rf(&format!("{name}-source")),
            build_ref: rf(name),
        }
    });
    let profile = NativeProfile::provision(
        data,
        store.clone(),
        File::open(f.dir.path().join("store-a")).unwrap(),
        executables,
        Box::new(Reader {
            workspace: f.dir.path().into(),
            store,
            calls: f.calls.clone(),
            approved: f.approved.clone(),
        }),
        AttemptSelection {
            reserve: original
                .selected_request("reserve", "reserve-a")
                .unwrap()
                .clone(),
            admit: Some(admit.clone()),
            cancellations: vec![],
            source_manifest_ref: Some(selection.source_manifest_ref.clone()),
        },
        Box::new(Approval),
    )
    .unwrap();
    (profile, selection, admit)
}

#[test]
fn actual_consent_snapshot_exclusive_expiry_generation_and_exact_capability_pins() {
    let f = Fixture::new();
    let (p, s, r) = profile(&f);
    let consent = Consent {
        identity: ConsentIdentity::controlled(),
        request: r.clone(),
        generation: ConsentGeneration::controlled(),
        calls: Cell::new(0),
        invalidate_inside: Cell::new(false),
    };
    let snapshot = consent.controller_snapshot(&p, &r, 1, &s, 10).unwrap();
    assert_eq!(snapshot.valid_through(), 19);
    for now in [10, 11, 19] {
        snapshot
            .pin(
                consent.controller_identity().unwrap(),
                ConsentBinding {
                    profile: &p,
                    request: &r,
                    revision: 1,
                    selection: &s,
                    checked_at: now,
                },
            )
            .unwrap();
    }
    assert_eq!(
        consent.calls.get(),
        1,
        "pure pins must not call authorize again"
    );
    assert!(snapshot.check(9).is_err());
    assert!(snapshot.check(20).is_err());
    let other = Consent {
        identity: ConsentIdentity::controlled(),
        request: r.clone(),
        generation: ConsentGeneration::controlled(),
        calls: Cell::new(0),
        invalidate_inside: Cell::new(false),
    };
    assert!(
        snapshot
            .pin(
                other.controller_identity().unwrap(),
                ConsentBinding {
                    profile: &p,
                    request: &r,
                    revision: 1,
                    selection: &s,
                    checked_at: 10
                }
            )
            .is_err()
    );
    consent.generation.invalidate();
    assert!(snapshot.check(10).is_err());
    let snapshot = other.controller_snapshot(&p, &r, 1, &s, 10).unwrap();
    drop(other);
    assert!(
        snapshot.check(10).is_err(),
        "dropping the actual issuer closes its snapshot"
    );
}

#[test]
fn callback_revocation_empty_future_and_unsafe_intervals_are_not_metadata_grants() {
    let f = Fixture::new();
    let (p, s, r) = profile(&f);
    let consent = Consent {
        identity: ConsentIdentity::controlled(),
        request: r.clone(),
        generation: ConsentGeneration::controlled(),
        calls: Cell::new(0),
        invalidate_inside: Cell::new(true),
    };
    assert!(consent.controller_snapshot(&p, &r, 1, &s, 10).is_err());
    for (from, expires, now) in [
        (10, 0, 10),
        (20, 20, 20),
        (11, 20, 10),
        (10, SAFE + 1, 10),
        (10, 20, 20),
    ] {
        let consent = Consent {
            identity: ConsentIdentity::controlled(),
            request: r.clone(),
            generation: ConsentGeneration::controlled(),
            calls: Cell::new(0),
            invalidate_inside: Cell::new(false),
        };
        assert!(
            ConsentSnapshot::capture(
                &consent,
                ConsentBinding {
                    profile: &p,
                    request: &r,
                    revision: 1,
                    selection: &s,
                    checked_at: now
                },
                from,
                expires,
                &consent.generation
            )
            .is_err()
        );
    }
    struct Legacy;
    impl AdmissionConsent for Legacy {
        fn authorize(
            &self,
            _: &NativeProfile,
            _: &serde_json::Value,
            _: u64,
            _: &Selection,
            _: u64,
        ) -> crate::Result<()> {
            Ok(())
        }
    }
    assert!(
        matches!(Legacy.controller_snapshot(&p,&r,1,&s,10),Err(e) if e.code()=="controller_consent_snapshot_unavailable")
    );
}

/// A data address is not a concrete trait capability identity, even when both
/// capabilities are non-ZST and simultaneously borrowed.
#[test]
fn distinct_nonzero_consent_capabilities_at_same_data_address_must_not_alias() {
    #[repr(transparent)]
    struct Denied(Consent);
    impl AdmissionConsent for Denied {
        fn authorize(
            &self,
            _: &NativeProfile,
            _: &serde_json::Value,
            _: u64,
            _: &Selection,
            _: u64,
        ) -> crate::Result<()> {
            Err(crate::Error("distinct_capability_denied"))
        }
    }

    let f = Fixture::new();
    let (p, s, r) = profile(&f);
    let denied = Denied(Consent {
        identity: ConsentIdentity::controlled(),
        request: r.clone(),
        generation: ConsentGeneration::controlled(),
        calls: Cell::new(0),
        invalidate_inside: Cell::new(false),
    });
    let grant: &dyn AdmissionConsent = &denied.0;
    let other: &dyn AdmissionConsent = &denied;
    assert!(std::mem::size_of_val(grant) > 0);
    assert!(std::mem::size_of_val(other) > 0);
    assert_eq!(
        std::ptr::from_ref(grant).cast::<()>(),
        std::ptr::from_ref(other).cast::<()>(),
    );
    let snapshot = grant.controller_snapshot(&p, &r, 1, &s, 10).unwrap();
    assert!(other.authorize(&p, &r, 1, &s, 10).is_err());
    assert!(other.controller_snapshot(&p, &r, 1, &s, 10).is_err());
    assert!(
        other
            .controller_identity()
            .and_then(|identity| snapshot.pin(
                identity,
                ConsentBinding {
                    profile: &p,
                    request: &r,
                    revision: 1,
                    selection: &s,
                    checked_at: 10,
                },
            ))
            .is_err(),
        "a distinct denying capability must not satisfy the original grant's pure pin",
    );

    #[repr(C)]
    struct Independent {
        inner: Consent,
        identity: ConsentIdentity,
    }
    impl AdmissionConsent for Independent {
        fn controller_identity(&self) -> crate::Result<&ConsentIdentity> {
            Ok(&self.identity)
        }
        fn authorize(
            &self,
            _: &NativeProfile,
            _: &serde_json::Value,
            _: u64,
            _: &Selection,
            _: u64,
        ) -> crate::Result<()> {
            Err(crate::Error("distinct_capability_denied"))
        }
    }
    let independent = Independent {
        inner: denied.0,
        identity: ConsentIdentity::controlled(),
    };
    let grant: &dyn AdmissionConsent = &independent.inner;
    let other: &dyn AdmissionConsent = &independent;
    assert_eq!(
        std::ptr::from_ref(grant).cast::<()>(),
        std::ptr::from_ref(other).cast::<()>()
    );
    let snapshot = grant.controller_snapshot(&p, &r, 1, &s, 10).unwrap();
    let binding = || ConsentBinding {
        profile: &p,
        request: &r,
        revision: 1,
        selection: &s,
        checked_at: 19,
    };
    assert!(
        snapshot
            .pin(grant.controller_identity().unwrap(), binding())
            .is_ok()
    );
    assert!(
        snapshot
            .pin(other.controller_identity().unwrap(), binding())
            .is_err()
    );
    independent.inner.generation.invalidate();
    assert!(
        snapshot
            .pin(grant.controller_identity().unwrap(), binding())
            .is_err()
    );
}

fn prepare_composer(f: &Fixture, key: &str) -> Request {
    let profile = f
        .engine
        .caller()
        .host
        .profile(&f.pins[2].profile_ref)
        .unwrap();
    let original = profile.selected_request("reserve", "reserve-c").unwrap();
    let sha = codec::structured_hash("reserve", original).unwrap();
    req(
        key,
        4,
        10,
        Control::PrepareEffect(PrepareEffect {
            caller: who("c"),
            assignment_revision: 1,
            operation: PilotOperation::Reserve,
            request_ref: ExactRef {
                id: "reserve-c".into(),
                sha256: sha.clone(),
            },
            request_sha256: sha,
        }),
    )
}
fn effect_budget() -> EffectBudget {
    EffectBudget::new(
        std::time::Instant::now() + Duration::from_secs(3),
        Arc::new(AtomicBool::new(false)),
    )
    .unwrap()
}

#[test]
fn current_effect_requires_exact_confirmed_preparation_and_fresh_eligibility() {
    let mut f = Fixture::new();
    f.initialize();
    let declare = f.declare("c", 2, 10);
    assert_eq!(f.apply(&declare).receipt.outcome, Outcome::Recorded);
    let preparation = prepare_composer(&f, "prepare-composer-current");
    let prepared = f.apply(&preparation);
    let prepared_ref = prepared.receipt.record_ref.as_ref().unwrap();
    let before = f.usage();
    let metadata = f
        .engine
        .controller_current_effect(&preparation.request_id, prepared_ref, 10, &effect_budget())
        .unwrap();
    assert_eq!(metadata.prepared_ref(), prepared_ref);
    assert_eq!(metadata.effect().caller, who("c"));
    assert_eq!(metadata.request()["request_id"], "reserve-c");
    metadata.check(11, &effect_budget()).unwrap();
    assert!(metadata.check(9, &effect_budget()).is_err());
    drop(metadata);
    assert_eq!(
        f.usage(),
        before,
        "current metadata must not publish or reserve"
    );
    assert!(
        f.engine
            .controller_current_effect(
                &preparation.request_id,
                &rf("wrong-prepared-ref"),
                10,
                &effect_budget()
            )
            .is_err()
    );
    let unknown = req(
        "current-mark-unknown",
        6,
        10,
        Control::MarkUnknown(MarkUnknown {
            caller: who("c"),
            assignment_revision: 1,
            reason: UnknownReason::NativeUnknown,
        }),
    );
    assert_eq!(f.apply(&unknown).receipt.outcome, Outcome::Recorded);
    assert_eq!(
        f.apply(&preparation).receipt,
        prepared.receipt,
        "historical prepare replay is still data"
    );
    assert!(
        matches!(f.engine.controller_current_effect(&preparation.request_id, prepared_ref, 10, &effect_budget()), Err(e) if e.reason == Reason::NativeUnknown)
    );
}

#[test]
fn current_effect_refuses_pending_preparation_and_expired_shared_unit() {
    let mut f = Fixture::new();
    f.initialize();
    let declare = f.declare("c", 2, 10);
    f.apply(&declare);
    let preparation = prepare_composer(&f, "pending-current-composer");
    let report = f
        .engine
        .apply_with(
            &encode(&preparation).unwrap(),
            &ConfirmCreationFailure(Cell::new(0)),
        )
        .unwrap();
    assert_eq!(report.durability, Durability::DurabilityUncertain);
    let prepared_ref = report.receipt.record_ref.as_ref().unwrap();
    assert!(
        f.engine
            .controller_current_effect(&preparation.request_id, prepared_ref, 10, &effect_budget())
            .is_err()
    );
    let confirmed = f.apply(&preparation);
    assert_eq!(confirmed.durability, Durability::Committed);
    let stop = Arc::new(AtomicBool::new(false));
    let budget = EffectBudget::new(
        std::time::Instant::now() + Duration::from_secs(3),
        stop.clone(),
    )
    .unwrap();
    stop.store(true, Ordering::Release);
    assert!(
        f.engine
            .controller_current_effect(&preparation.request_id, prepared_ref, 10, &budget)
            .is_err()
    );
    f.approved.store(false, Ordering::SeqCst);
    assert!(
        f.engine
            .controller_current_effect(&preparation.request_id, prepared_ref, 10, &effect_budget())
            .is_err()
    );
}

#[test]
fn controller_mutator_shares_absolute_deadline_under_actual_guard_contention() {
    let mut f = Fixture::new();
    f.initialize();
    let declare = f.declare("c", 2, 10);
    f.apply(&declare);
    let prepare = prepare_composer(&f, "budgeted-prepare");
    let root = f.dir.path().to_owned();
    let (tx, rx) = std::sync::mpsc::channel();
    let holder = std::thread::spawn(move || {
        let guard = WorkspaceGuard::existing(&root, Duration::ZERO).unwrap();
        tx.send(()).unwrap();
        std::thread::sleep(Duration::from_millis(180));
        drop(guard);
    });
    rx.recv().unwrap();
    let start = std::time::Instant::now();
    let budget = EffectBudget::new(
        start + Duration::from_millis(60),
        Arc::new(AtomicBool::new(false)),
    )
    .unwrap();
    let failed = f
        .engine
        .controller_apply(&encode(&prepare).unwrap(), &budget);
    let elapsed = start.elapsed();
    holder.join().unwrap();
    assert!(failed.is_err());
    assert!(
        elapsed < Duration::from_millis(160),
        "must not renew the three-second guard wait"
    );
    assert!(
        !store::load(f.engine.caller())
            .unwrap()
            .entries
            .contains_key(&prepare.request_id)
    );
    let report = f
        .engine
        .controller_apply(&encode(&prepare).unwrap(), &effect_budget())
        .unwrap();
    assert_eq!(report.receipt.outcome, Outcome::Recorded);
    let replay = f
        .engine
        .controller_apply(&encode(&prepare).unwrap(), &effect_budget())
        .unwrap();
    assert_eq!(report.receipt, replay.receipt);
}

#[test]
fn missing_selection_epoch_enrollment_is_default_deny_not_a_pointer_fallback() {
    struct Legacy(Box<dyn CoordinationHost>);
    impl CoordinationHost for Legacy {
        fn authorize_control(&self, r: &Request, c: &Control) -> crate::Result<()> {
            self.0.authorize_control(r, c)
        }
        fn authorize_read(&self, a: &str) -> crate::Result<()> {
            self.0.authorize_read(a)
        }
        fn profile(&self, r: &ExactRef) -> crate::Result<&NativeProfile> {
            self.0.profile(r)
        }
        fn sources(
            &self,
            c: &Caller,
            revision: u64,
            now: u64,
        ) -> crate::Result<SelectedSources<'_>> {
            self.0.sources(c, revision, now)
        }
    }
    let mut f = Fixture::new();
    f.initialize();
    let declare = f.declare("c", 2, 10);
    f.apply(&declare);
    let preparation = prepare_composer(&f, "legacy-prepared");
    let report = f.apply(&preparation);
    let mut caller = f.engine.into_caller();
    caller.host = Box::new(Legacy(caller.host));
    let engine = NativeCoordination::provision(caller);
    assert!(
        matches!(engine.controller_current_effect(&preparation.request_id, report.receipt.record_ref.as_ref().unwrap(), 10, &effect_budget()), Err(e) if e.reason == Reason::ProfileUnqualified)
    );
}

#[test]
fn controller_and_reporting_projection_allow_guarded_bounded_local_source_reads_and_detect_drift() {
    struct Probe {
        base: Box<dyn CoordinationHost>,
        root: PathBuf,
        guarded: Rc<std::cell::RefCell<Vec<bool>>>,
        drift: Rc<Cell<bool>>,
    }
    impl CoordinationHost for Probe {
        fn authorize_control(&self, r: &Request, c: &Control) -> crate::Result<()> {
            self.base.authorize_control(r, c)
        }
        fn authorize_read(&self, a: &str) -> crate::Result<()> {
            self.base.authorize_read(a)
        }
        fn profile(&self, r: &ExactRef) -> crate::Result<&NativeProfile> {
            self.base.profile(r)
        }
        fn sources(
            &self,
            c: &Caller,
            revision: u64,
            now: u64,
        ) -> crate::Result<SelectedSources<'_>> {
            let guarded = match WorkspaceGuard::existing(&self.root, Duration::ZERO) {
                Ok(guard) => {
                    drop(guard);
                    false
                }
                Err(error) if error.code() == "workspace_lock_busy" => true,
                Err(error) => return Err(error),
            };
            self.guarded.borrow_mut().push(guarded);
            if self.drift.replace(false) {
                fs::write(self.root.join("a/a"), b"z")?;
            }
            self.base.sources(c, revision, now)
        }
    }
    let mut f = Fixture::new();
    f.initialize();
    let declaration = f.declare("a", 2, 10);
    assert_eq!(f.apply(&declaration).receipt.outcome, Outcome::Recorded);
    let guarded = Rc::new(std::cell::RefCell::new(vec![]));
    let drift = Rc::new(Cell::new(false));
    let mut caller = f.engine.into_caller();
    caller.host = Box::new(Probe {
        base: caller.host,
        root: f.dir.path().into(),
        guarded: guarded.clone(),
        drift: drift.clone(),
    });
    // Establish that the probe itself can acquire the isolated workspace lock.
    caller.host.sources(&who("a"), 1, 10).unwrap();
    assert_eq!(*guarded.borrow(), vec![false]);
    f.engine = NativeCoordination::provision(caller);
    let query = ProgressQuery {
        contract: CONTRACT.into(),
        authority_id: "authority".into(),
        batch_ref: f.batch.batch_ref.clone(),
        now_unix_ms: 10,
        max_age_ms: 240000,
    };
    let projection = f
        .engine
        .controller_projection(&query, &effect_budget())
        .unwrap();
    assert_eq!(projection.progress().rows[0].source_state, "current");
    assert_eq!(*guarded.borrow(), vec![false, true]);
    drift.set(true);
    let guard = WorkspaceGuard::existing(f.dir.path(), Duration::ZERO).unwrap();
    let snapshot = reporting_snapshot_with_guard(
        f.dir.path(),
        &encode(&query).unwrap(),
        &guard,
        f.engine.caller(),
    )
    .unwrap();
    // Bounded local SourceResolver reads are allowed under this guard and detect
    // actual file drift. Native/runtime/proof-reader and receiver I/O stay outside.
    assert_eq!(snapshot.basis().rows[0].source_state, "mismatch");
    assert_eq!(*guarded.borrow(), vec![false, true, true]);
    drop(guard);
    let history = store::load(f.engine.caller()).unwrap();
    assert_eq!(history.frames, 4);
    assert!(
        history
            .state
            .slots
            .values()
            .all(|slot| slot.effects.is_empty())
    );
    println!(
        "ARC0038 expected boundary: controller_projection and J reporting_snapshot allow bounded local selected-source validation under WorkspaceGuard and detect drift; no effects claimed"
    );
}

#[test]
fn controller_semantic_authorization_preemption_spends_no_publication_budget() {
    struct Preempt(Arc<AtomicBool>);
    impl SemanticAuthority for Preempt {
        fn authorize(&self, _: &Request) -> crate::Result<()> {
            self.0.store(true, Ordering::Release);
            Ok(())
        }
    }
    let mut f = Fixture::new();
    f.initialize();
    let stopped = Arc::new(AtomicBool::new(false));
    let guard = WorkspaceGuard::existing(f.dir.path(), Duration::ZERO).unwrap();
    let grant = TrustedRunOwner::provision(
        &guard,
        f.engine.caller(),
        f.batch.batch_ref.clone(),
        rf("operator"),
        Box::new(Preempt(stopped.clone())),
    )
    .unwrap();
    drop(guard);
    let request = req(
        "preempted-exclude",
        2,
        10,
        Control::Exclude(Exclude {
            assignment_id: "b".into(),
            reason: "explicit operator decision".into(),
        }),
    );
    let before = f.usage();
    let budget =
        EffectBudget::new(std::time::Instant::now() + Duration::from_secs(3), stopped).unwrap();
    let result =
        f.engine
            .controller_service(&request, SemanticAuthorization::Exclude(&grant), &budget);
    assert!(matches!(result, Err(error) if error.reason == Reason::StorageUncertain));
    assert_eq!(f.usage(), before);
    assert!(
        !store::load(f.engine.caller())
            .unwrap()
            .entries
            .contains_key(&request.request_id)
    );
}
