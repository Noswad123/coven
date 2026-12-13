//! Actual ARC-0033 profile and ARC-0035 selection, with a private consent issuer.
//! These tests establish snapshot mechanics, not an execution/evidence permit.
use super::*;
use crate::coordination::native::{
    ConsentBinding, ConsentGeneration, ConsentIdentity, ConsentSnapshot, EffectBudget,
};
use std::cell::RefCell;
#[cfg(unix)]
#[path = "selected_domain_matrix_tests.rs"]
mod selected_domain_matrix_tests;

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

pub(super) struct DomainCountIo(pub(super) Cell<usize>);
impl EvidenceIo for DomainCountIo {
    fn mkdir(&self, p: &Path) -> std::io::Result<()> {
        self.0.set(self.0.get() + 1);
        storage::SystemEvidenceIo.mkdir(p)
    }
    fn temporary(&self, p: &Path) -> std::io::Result<tempfile::NamedTempFile> {
        self.0.set(self.0.get() + 1);
        storage::SystemEvidenceIo.temporary(p)
    }
    fn write(&self, f: &mut File, b: &[u8]) -> std::io::Result<()> {
        self.0.set(self.0.get() + 1);
        storage::SystemEvidenceIo.write(f, b)
    }
    fn sync_file(&self, f: &File) -> std::io::Result<()> {
        self.0.set(self.0.get() + 1);
        storage::SystemEvidenceIo.sync_file(f)
    }
    fn link(&self, a: &Path, b: &Path) -> std::io::Result<()> {
        self.0.set(self.0.get() + 1);
        storage::SystemEvidenceIo.link(a, b)
    }
    fn sync_dir(&self, p: &Path) -> std::io::Result<()> {
        self.0.set(self.0.get() + 1);
        storage::SystemEvidenceIo.sync_dir(p)
    }
    fn cleanup(&self, t: tempfile::NamedTempFile) -> std::io::Result<()> {
        self.0.set(self.0.get() + 1);
        storage::SystemEvidenceIo.cleanup(t)
    }
}

#[test]
fn selected_domain_actual_apply_and_confirmed_replay_deny_before_any_io() {
    let mut f = Fixture::with_selected_domain(None, true);
    let historical = f.bind("domain-historical", 0, 10);
    assert_eq!(f.apply(&historical).durability, Durability::Committed);
    let fresh = f.bind("domain-fresh", 2, 10);
    let reads = f.calls.load(Ordering::SeqCst);
    let usage = f.usage();
    f.selected_domain.select_intent().unwrap();
    let before = snapshot(f.dir.path());
    let io = DomainCountIo(Cell::new(0));
    for request in [&historical, &fresh] {
        let bytes = encode(request).unwrap();
        assert_eq!(
            f.engine.apply_with(&bytes, &io).unwrap_err().reason,
            Reason::Unauthorized
        );
        assert_eq!(
            f.engine
                .controller_apply_with(&bytes, &effect_budget(), &io)
                .unwrap_err()
                .reason,
            Reason::Unauthorized
        );
        assert_eq!(
            f.engine.apply(&bytes).unwrap_err().reason,
            Reason::Unauthorized
        );
    }
    assert_eq!(io.0.get(), 0);
    assert_eq!(f.calls.load(Ordering::SeqCst), reads);
    assert_eq!(f.usage(), usage);
    assert_eq!(snapshot(f.dir.path()), before);
}

#[test]
fn selected_domain_actual_retained_effect_projection_and_reporting_retire() {
    let mut f = Fixture::with_selected_domain(None, true);
    f.initialize();
    let declare = f.declare("c", 2, 10);
    f.apply(&declare);
    let request = prepare_composer(&f, "domain-current");
    let report = f.apply(&request);
    let prepared = report.receipt.record_ref.as_ref().unwrap();
    let budget = effect_budget();
    let effect = f
        .engine
        .controller_current_effect(&request.request_id, prepared, 10, &budget)
        .unwrap();
    let selector = crate::native_profile::ProofSelector::decode(
        &encode(&json!({"kind":"receipt","request":effect.request()})).unwrap(),
    )
    .unwrap();
    let header = ImportHeader {
        contract: CONTRACT.into(),
        authority_id: "authority".into(),
        request_id: "domain-native-verify".into(),
        expected_revision: 6,
        at_unix_ms: 10,
        caller: who("c"),
        assignment_revision: 1,
        source_manifest_ref: None,
        profile_ref: f.pins[2].profile_ref.clone(),
    };
    let query = ProgressQuery {
        contract: CONTRACT.into(),
        authority_id: "authority".into(),
        batch_ref: f.batch.batch_ref.clone(),
        now_unix_ms: 10,
        max_age_ms: 240000,
    };
    let projection = f.engine.controller_projection(&query, &budget).unwrap();
    let guard = budget.guard(f.dir.path()).unwrap();
    let material = store::reporting_snapshot_with_guard(
        f.dir.path(),
        &encode(&query).unwrap(),
        &guard,
        f.engine.caller(),
    )
    .unwrap();
    effect.check(10, &budget).unwrap();
    projection.check().unwrap();
    f.selected_domain.select_intent().unwrap();
    assert_eq!(
        effect.check(10, &budget).unwrap_err().code(),
        "scope_guard_retired"
    );
    assert_eq!(
        projection.check().unwrap_err().code(),
        "scope_guard_retired"
    );
    assert!(!material.valid_at(10));
    assert_eq!(
        f.engine
            .controller_validate_projection(&projection, &guard, &budget)
            .unwrap_err()
            .reason,
        Reason::Unauthorized
    );
    assert_eq!(
        f.engine
            .controller_current_effect(&request.request_id, prepared, 10, &budget)
            .err()
            .unwrap()
            .reason,
        Reason::Unauthorized
    );
    let reads = f.calls.load(Ordering::SeqCst);
    assert_eq!(
        f.engine
            .controller_verify_native(&header, selector, &budget)
            .err()
            .unwrap()
            .reason,
        Reason::Unauthorized
    );
    assert_eq!(f.calls.load(Ordering::SeqCst), reads);
    assert_eq!(
        store::progress_with_guard(
            f.dir.path(),
            &encode(&query).unwrap(),
            &guard,
            f.engine.caller()
        )
        .err()
        .unwrap()
        .reason,
        Reason::Unauthorized
    );
    assert_eq!(
        f.engine
            .controller_original_request(prepared, &budget)
            .err()
            .unwrap()
            .reason,
        Reason::Unauthorized
    );
}

struct DomainCountHost(Rc<Cell<usize>>);
impl CoordinationHost for DomainCountHost {
    fn authorize_control(&self, _: &Request, _: &Control) -> crate::Result<()> {
        self.0.set(self.0.get() + 1);
        Ok(())
    }
    fn authorize_read(&self, _: &str) -> crate::Result<()> {
        self.0.set(self.0.get() + 1);
        Ok(())
    }
    fn profile(&self, _: &ExactRef) -> crate::Result<&NativeProfile> {
        self.0.set(self.0.get() + 1);
        Err(crate::Error("domain_test_callback"))
    }
    fn sources(&self, _: &Caller, _: u64, _: u64) -> crate::Result<SelectedSources<'_>> {
        self.0.set(self.0.get() + 1);
        Err(crate::Error("domain_test_callback"))
    }
}
struct DomainInventoryAction {
    base: Box<dyn InventoryHost>,
    action: RefCell<Option<Box<dyn FnOnce()>>>,
}
impl InventoryHost for DomainInventoryAction {
    fn validate(
        &self,
        r: &InventoryRequirement<'_>,
        a: BudgetInventory,
    ) -> crate::Result<Vec<u64>> {
        let result = self.base.validate(r, a)?;
        if let Some(action) = self.action.borrow_mut().take() {
            action();
        }
        Ok(result)
    }
}
#[test]
fn selected_domain_inventory_selector_loss_refuses_bind_and_sticks_after_repair() {
    let mut f = Fixture::new();
    let member = f.selected_domain.member().unwrap();
    let path = f.selected_domain.selected_path().to_owned();
    let saved = path.with_extension("saved");
    let (lose, restore) = (path.clone(), saved.clone());
    let mut caller = f.engine.into_caller();
    caller.inventory.map_inner(|base| {
        Box::new(DomainInventoryAction {
            base,
            action: RefCell::new(Some(Box::new(move || fs::rename(lose, restore).unwrap()))),
        })
    });
    f.engine = NativeCoordination::provision(caller);
    let request = f.bind("missing-selector-bind", 0, 10);
    let usage = f.usage();
    let io = DomainCountIo(Cell::new(0));
    assert_eq!(
        f.engine
            .apply_with(&encode(&request).unwrap(), &io)
            .unwrap_err()
            .reason,
        Reason::StorageUncertain
    );
    assert_eq!(io.0.get(), 0);
    assert_eq!(f.usage(), usage);
    assert!(!f.dir.path().join("state/coordination-native-v1").exists());
    fs::rename(saved, path).unwrap();
    assert_eq!(member.admit().err().unwrap().code(), "scope_guard_retired");
    let guard = WorkspaceGuard::existing(f.dir.path(), Duration::ZERO).unwrap();
    let old = f.engine.caller();
    let callbacks = Rc::new(Cell::new(0));
    let restored = TrustedCoordinationCaller::provision(
        &guard,
        member,
        old.authority.clone(),
        old.workspace.clone(),
        old.batches.clone(),
        Box::new(DomainCountHost(callbacks.clone())),
        Box::new(LiveInventory {
            root: old.root.clone(),
            workspace: old.workspace.clone(),
            identity: old.root_identity.clone(),
            complete: Rc::new(Cell::new(true)),
        }),
        old.budget.clone(),
    );
    assert_eq!(restored.err().unwrap().code(), "scope_guard_retired");
    assert_eq!(callbacks.get(), 0);
}

struct DomainSourceAction {
    selection: HostSelection,
    armed: Rc<Cell<bool>>,
    action: Box<dyn Fn()>,
}
impl SourceHost for DomainSourceAction {
    fn select(&self, _: &Caller, _: u64) -> crate::Result<HostSelection> {
        if self.armed.get() {
            (self.action)();
        }
        Ok(self.selection.clone())
    }
}
struct DomainSourceHost {
    base: Box<dyn CoordinationHost>,
    source: Sources,
}
impl CoordinationHost for DomainSourceHost {
    fn authorize_control(&self, r: &Request, c: &Control) -> crate::Result<()> {
        self.base.authorize_control(r, c)
    }
    fn authorize_read(&self, a: &str) -> crate::Result<()> {
        self.base.authorize_read(a)
    }
    fn profile(&self, r: &ExactRef) -> crate::Result<&NativeProfile> {
        self.base.profile(r)
    }
    fn sources(&self, c: &Caller, r: u64, n: u64) -> crate::Result<SelectedSources<'_>> {
        if c == &self.source.caller {
            return Ok(SelectedSources {
                resolver: &self.source.resolver,
                resolved: &self.source.resolved,
                check: &self.source.check,
            });
        }
        self.base.sources(c, r, n)
    }
}
fn domain_source_callback_case(lose_selector: bool) {
    let mut f = Fixture::new();
    f.initialize();
    let declaration = f.declare("a", 2, 10);
    f.apply(&declaration);
    let callbacks = Rc::new(Cell::new(0));
    let source_calls = Rc::new(Cell::new(0));
    let guard = WorkspaceGuard::existing(f.dir.path(), Duration::ZERO).unwrap();
    let old = f.engine.caller();
    let retained = Rc::new(
        TrustedCoordinationCaller::provision(
            &guard,
            f.selected_domain.member().unwrap(),
            old.authority.clone(),
            old.workspace.clone(),
            old.batches.clone(),
            Box::new(DomainCountHost(callbacks.clone())),
            Box::new(LiveInventory {
                root: old.root.clone(),
                workspace: old.workspace.clone(),
                identity: old.root_identity.clone(),
                complete: Rc::new(Cell::new(true)),
            }),
            old.budget.clone(),
        )
        .unwrap(),
    );
    drop(guard);
    let armed = Rc::new(Cell::new(false));
    let path = f.selected_domain.selected_path().to_owned();
    let saved = path.with_extension("saved");
    let (lose, restore) = (path.clone(), saved.clone());
    let entered = source_calls.clone();
    let resolver = SourceResolver::provision(
        Box::new(DomainSourceAction {
            selection: source_selection(&f.dir.path().join("a")),
            armed: armed.clone(),
            action: Box::new(move || {
                let first = entered.get() == 0;
                entered.set(entered.get() + 1);
                assert_eq!(
                    retained
                        .host
                        .authorize_read("authority")
                        .unwrap_err()
                        .code(),
                    "selected_domain_busy"
                );
                assert_eq!(
                    retained
                        .host
                        .profile(&rf("retained-profile"))
                        .err()
                        .unwrap()
                        .code(),
                    "selected_domain_busy"
                );
                if lose_selector && first {
                    fs::rename(&lose, &restore).unwrap();
                }
            }),
        }),
        240000,
    )
    .unwrap();
    let (resolved, check) = resolver
        .resolve(&who("a"), 1, "bounded controlled task", 10)
        .unwrap();
    let mut caller = f.engine.into_caller();
    caller.host.map_inner(|base| {
        Box::new(DomainSourceHost {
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
    f.engine = NativeCoordination::provision(caller);
    armed.set(true);
    let query = ProgressQuery {
        contract: CONTRACT.into(),
        authority_id: "authority".into(),
        batch_ref: f.batch.batch_ref.clone(),
        now_unix_ms: 10,
        max_age_ms: 240000,
    };
    let result = f.engine.controller_projection(&query, &effect_budget());
    assert!(source_calls.get() > 0);
    assert_eq!(
        callbacks.get(),
        0,
        "retained qualified Host must not reach its base from SourceHost.validate"
    );
    if lose_selector {
        assert_eq!(result.err().unwrap().reason, Reason::Unauthorized);
        fs::rename(saved, path).unwrap();
        assert_eq!(
            f.engine.caller().domain.admit().err().unwrap().code(),
            "scope_guard_retired"
        );
    } else {
        result.unwrap().check().unwrap();
    }
}
#[test]
fn selected_domain_source_validate_reentry_denies_retained_qualified_host() {
    domain_source_callback_case(false);
}
#[test]
fn selected_domain_source_selector_loss_retires_before_projection_and_stays_retired() {
    domain_source_callback_case(true);
}
#[test]
fn selected_domain_actual_caller_constructor_and_retained_host_fallback_have_zero_callbacks() {
    let f = Fixture::with_selected_domain(None, true);
    let guard = WorkspaceGuard::existing(f.dir.path(), Duration::ZERO).unwrap();
    let calls = Rc::new(Cell::new(0));
    let old = f.engine.caller();
    let member = f.selected_domain.member().unwrap();
    let caller = TrustedCoordinationCaller::provision(
        &guard,
        member.fork().unwrap(),
        old.authority.clone(),
        old.workspace.clone(),
        old.batches.clone(),
        Box::new(DomainCountHost(calls.clone())),
        Box::new(LiveInventory {
            root: old.root.clone(),
            workspace: old.workspace.clone(),
            identity: old.root_identity.clone(),
            complete: Rc::new(Cell::new(true)),
        }),
        old.budget.clone(),
    )
    .unwrap();
    f.selected_domain.select_intent().unwrap();
    assert_eq!(
        caller.host.authorize_read("authority").unwrap_err().code(),
        "scope_guard_retired"
    );
    assert_eq!(
        caller
            .host
            .profile(&f.pins[0].profile_ref)
            .err()
            .unwrap()
            .code(),
        "scope_guard_retired"
    );
    let control = f.bind("domain-fallback", 0, 10).control;
    assert_eq!(
        caller
            .host
            .selected_profile(&control, &f.pins[0].profile_ref)
            .err()
            .unwrap()
            .code(),
        "scope_guard_retired"
    );
    let result = TrustedCoordinationCaller::provision(
        &guard,
        member,
        old.authority.clone(),
        old.workspace.clone(),
        old.batches.clone(),
        Box::new(DomainCountHost(calls.clone())),
        Box::new(LiveInventory {
            root: old.root.clone(),
            workspace: old.workspace.clone(),
            identity: old.root_identity.clone(),
            complete: Rc::new(Cell::new(true)),
        }),
        old.budget.clone(),
    );
    assert_eq!(result.err().unwrap().code(), "scope_guard_retired");
    assert_eq!(calls.get(), 0);
}

#[test]
fn selected_domain_actual_public_reentry_denies_without_blocking_other_authority() {
    let f = Fixture::with_selected_domain(None, true);
    let mut other = Fixture::new();
    other.initialize();
    let query = ProgressQuery {
        contract: CONTRACT.into(),
        authority_id: "authority".into(),
        batch_ref: f.batch.batch_ref.clone(),
        now_unix_ms: 10,
        max_age_ms: 240000,
    };
    let member = f.selected_domain.member().unwrap();
    member
        .callback(|| {
            assert_eq!(
                f.engine
                    .controller_projection(&query, &effect_budget())
                    .err()
                    .unwrap()
                    .reason,
                Reason::Unauthorized
            );
            let mut independent_query = query.clone();
            independent_query.batch_ref = other.batch.batch_ref.clone();
            other
                .engine
                .controller_projection(&independent_query, &effect_budget())
                .unwrap();
            Ok(())
        })
        .unwrap();
}

#[test]
fn selected_domain_owned_socket_receipt_is_pending_without_issuer() {
    use crate::coordination::native::bootstrap_transport;
    use sha2::{Digest, Sha256};
    use std::os::unix::net::UnixStream;
    let f = Fixture::new();
    let (parent, child) = UnixStream::pair().unwrap();
    let unit = crate::team_controller::ControlUnit::metadata().unwrap();
    let binding = b"owned bootstrap binding with original nonce";
    let member = f.selected_domain.member().unwrap();
    bootstrap_transport::send(&parent, &member, binding, &unit).unwrap();
    let selected_parent = File::open(f.dir.path().join("state")).unwrap();
    let received = bootstrap_transport::receive(
        &child,
        f.dir.path(),
        f.engine.caller().workspace.clone(),
        "authority",
        &selected_parent,
        &unit,
    )
    .unwrap();
    received
        .validate_context(
            f.dir.path(),
            &f.engine.caller().workspace,
            "authority",
            &identity(&selected_parent).unwrap(),
            &Sha256::digest(binding).into(),
        )
        .unwrap();
    assert_eq!(
        received
            .validate_context(
                f.dir.path(),
                &f.engine.caller().workspace,
                "authority",
                &identity(&selected_parent).unwrap(),
                &[0; 32]
            )
            .unwrap_err()
            .code(),
        "selected_bootstrap_binding"
    );
    // PendingSelection has neither member() nor an issuer. Receipt and data
    // validation cannot retire or replace the original selected owner.
    drop(received);
    member.admit().unwrap().check().unwrap();
}

struct DomainReenterHost {
    base: Box<dyn CoordinationHost>,
    action: Box<dyn Fn()>,
}
impl CoordinationHost for DomainReenterHost {
    fn authorize_control(&self, r: &Request, c: &Control) -> crate::Result<()> {
        (self.action)();
        self.base.authorize_control(r, c)
    }
    fn authorize_read(&self, a: &str) -> crate::Result<()> {
        self.base.authorize_read(a)
    }
    fn profile(&self, r: &ExactRef) -> crate::Result<&NativeProfile> {
        self.base.profile(r)
    }
    fn sources(&self, c: &Caller, r: u64, n: u64) -> crate::Result<SelectedSources<'_>> {
        self.base.sources(c, r, n)
    }
}

#[test]
fn selected_domain_actual_outer_host_callback_reentry_denies_before_guard_acquisition() {
    let mut f = Fixture::with_selected_domain(None, true);
    let mut other = Fixture::new();
    other.initialize();
    let query = ProgressQuery {
        contract: CONTRACT.into(),
        authority_id: "authority".into(),
        batch_ref: f.batch.batch_ref.clone(),
        now_unix_ms: 10,
        max_age_ms: 240000,
    };
    let guard = WorkspaceGuard::existing(f.dir.path(), Duration::ZERO).unwrap();
    let old = f.engine.caller();
    let retained_callbacks = Rc::new(Cell::new(0));
    let second = NativeCoordination::provision(
        TrustedCoordinationCaller::provision(
            &guard,
            f.selected_domain.member().unwrap(),
            old.authority.clone(),
            old.workspace.clone(),
            old.batches.clone(),
            Box::new(DomainCountHost(retained_callbacks.clone())),
            Box::new(LiveInventory {
                root: old.root.clone(),
                workspace: old.workspace.clone(),
                identity: old.root_identity.clone(),
                complete: Rc::new(Cell::new(true)),
            }),
            old.budget.clone(),
        )
        .unwrap(),
    );
    drop(guard);
    let calls = Rc::new(Cell::new(0));
    let count = calls.clone();
    let mut caller = f.engine.into_caller();
    caller.host.map_inner(|base| {
        Box::new(DomainReenterHost {
            base,
            action: Box::new(move || {
                count.set(count.get() + 1);
                assert_eq!(
                    second
                        .caller()
                        .host
                        .authorize_read("authority")
                        .unwrap_err()
                        .code(),
                    "selected_domain_busy"
                );
                assert_eq!(
                    second
                        .controller_projection(&query, &effect_budget())
                        .err()
                        .unwrap()
                        .reason,
                    Reason::Unauthorized
                );
                let mut independent = query.clone();
                independent.batch_ref = other.batch.batch_ref.clone();
                other
                    .engine
                    .controller_projection(&independent, &effect_budget())
                    .unwrap();
            }),
        })
    });
    f.engine = NativeCoordination::provision(caller);
    let request = f.bind("domain-real-callback", 0, 10);
    assert_eq!(f.apply(&request).durability, Durability::Committed);
    assert_eq!(calls.get(), 1);
    assert_eq!(retained_callbacks.get(), 0);
}

#[test]
fn selected_domain_controlled_parent_refuses_actual_socket_transfer_before_send() {
    use crate::coordination::native::bootstrap_transport;
    use std::io::Read;
    use std::os::unix::net::UnixStream;
    let f = Fixture::with_selected_domain(None, true);
    let (parent, mut child) = UnixStream::pair().unwrap();
    let unit = crate::team_controller::ControlUnit::metadata().unwrap();
    assert_eq!(
        bootstrap_transport::send(
            &parent,
            &f.selected_domain.member().unwrap(),
            b"binding",
            &unit
        )
        .unwrap_err()
        .code(),
        "selected_domain_transfer_cold"
    );
    child.set_nonblocking(true).unwrap();
    assert_eq!(
        child.read(&mut [0]).unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
}

#[test]
fn selected_domain_authorize_callback_raw_alias_entry_is_busy_before_io_or_budget() {
    use crate::native_sources::artifacts::{ArtifactStore, SelectedRaw};
    struct Reenter {
        base: Box<dyn CoordinationHost>,
        action: Box<dyn Fn() -> crate::Result<()>>,
    }
    impl CoordinationHost for Reenter {
        fn authorize_control(&self, r: &Request, c: &Control) -> crate::Result<()> {
            (self.action)()?;
            self.base.authorize_control(r, c)
        }
        fn authorize_read(&self, a: &str) -> crate::Result<()> {
            self.base.authorize_read(a)
        }
        fn profile(&self, r: &ExactRef) -> crate::Result<&NativeProfile> {
            self.base.profile(r)
        }
        fn sources(&self, c: &Caller, r: u64, n: u64) -> crate::Result<SelectedSources<'_>> {
            self.base.sources(c, r, n)
        }
    }
    let mut f = Fixture::new();
    let root = f.dir.path().to_owned();
    let body = b"raw callback entry";
    let reference = ExactRef {
        id: "raw-callback".into(),
        sha256: codec::bytes_hash(body),
    };
    let guard = WorkspaceGuard::existing(&root, Duration::ZERO).unwrap();
    storage::prepare_directory(&guard, Path::new("state/coordination-native-v1")).unwrap();
    let raw = Rc::new(std::cell::RefCell::new(
        ArtifactStore::provision_guarded(
            &guard,
            f.engine.caller().workspace.clone(),
            "callback-entry",
            vec![SelectedRaw {
                reference: reference.clone(),
                bytes: body.len(),
            }],
            f.budget.clone(),
            f.selected_domain.pin().unwrap(),
        )
        .unwrap(),
    ));
    let reservation = Rc::new(std::cell::RefCell::new(
        f.budget.reserve_metadata(&guard, body.len(), 0).unwrap(),
    ));
    let usage = f.budget.inventory(&guard).unwrap();
    drop(guard);
    let delegate = Rc::new(DomainCountIo(Cell::new(0)));
    let callbacks = Rc::new(Cell::new(0));
    let alias = raw.clone();
    let budget = f.budget.clone();
    let (path, io, entered) = (root.clone(), delegate.clone(), callbacks.clone());
    let mut caller = f.engine.into_caller();
    caller.host.map_inner(|base| {
        Box::new(Reenter {
            base,
            action: Box::new(move || {
                entered.set(entered.get() + 1);
                // This succeeds only before common apply acquires its native guard.
                let guard = WorkspaceGuard::existing(&path, Duration::ZERO)?;
                let before = budget.inventory(&guard)?;
                assert_eq!(
                    alias
                        .borrow_mut()
                        .materialize(&guard, 0, body)
                        .err()
                        .unwrap()
                        .code(),
                    "scope_guard_busy"
                );
                assert_eq!(
                    alias
                        .borrow_mut()
                        .materialize_reserved_with(
                            &guard,
                            &reference,
                            body,
                            &mut reservation.borrow_mut(),
                            io.as_ref()
                        )
                        .err()
                        .unwrap()
                        .code(),
                    "scope_guard_busy"
                );
                assert_eq!(io.0.get(), 0);
                assert_eq!(budget.inventory(&guard)?, before);
                Err(crate::Error("raw_reentry_outer_refusal"))
            }),
        })
    });
    f.engine = NativeCoordination::provision(caller);
    let request = f.bind("raw-reentry-bind", 0, 10);
    let native_io = DomainCountIo(Cell::new(0));
    assert_eq!(
        f.engine
            .apply_with(&encode(&request).unwrap(), &native_io)
            .unwrap_err()
            .reason,
        Reason::Unauthorized
    );
    assert_eq!(callbacks.get(), 1);
    assert_eq!(native_io.0.get(), 0);
    assert_eq!(delegate.0.get(), 0);
    assert_eq!(f.usage(), usage);
    assert_eq!(store::load(f.engine.caller()).unwrap().frames, 0);
    assert!(
        !root
            .join("state/coordination-native-v1/raw-callback-entry/0.raw")
            .exists()
    );
    // Busy refusal is transient: the same live domain and retained raw alias
    // can progress after the callback guard releases, without a fresh issuer.
    f.engine.caller().domain.admit().unwrap().check().unwrap();
    let guard = WorkspaceGuard::existing(&root, Duration::ZERO).unwrap();
    assert_eq!(
        raw.borrow_mut().materialize(&guard, 0, body).unwrap().1,
        storage::Delivery::Committed
    );
    assert_eq!(store::load(f.engine.caller()).unwrap().frames, 0);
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
    caller.host.map_inner(|base| Box::new(Legacy(base)));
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
    caller.host.map_inner(|base| {
        Box::new(Probe {
            base,
            root: f.dir.path().into(),
            guarded: guarded.clone(),
            drift: drift.clone(),
        })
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
