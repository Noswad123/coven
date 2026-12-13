//! Four-role integration uses real private verifier/source/store capabilities.
use super::*;
use crate::coordination::native::semantics as service;
use std::collections::BTreeMap;
#[path = "../../../../../team_controller/tests/native_run.rs"]
mod controller_run;
#[cfg(unix)]
mod directory;
mod linked;
mod review;
mod semantic_current;

#[test]
fn guarded_projection_sorts_once_and_latest_import_wins_for_each_row() {
    let mut f = Flow::new();
    f.d.initialize();
    f.declare("c");
    f.reserve("c");
    for name in ["a", "b"] {
        f.declare(name);
        f.reserve(name);
    }
    for name in ["a", "b"] {
        f.import(
            name,
            "observation",
            "",
            &format!("zz-old-observation-{name}"),
            11,
        );
    }
    for name in ["a", "b"] {
        f.import(
            name,
            "observation",
            "",
            &format!("aa-new-observation-{name}"),
            12,
        );
    }
    let history = store::load(f.d.f.engine.caller()).unwrap();
    let frames = history.frames;
    let expected = ["a", "b"].map(|name| {
        let old = &history.entries[&format!("zz-old-observation-{name}")];
        let new = &history.entries[&format!("aa-new-observation-{name}")];
        assert!(old.stage.revision < new.stage.revision);
        assert!(
            new.stage.request.as_ref().unwrap().request_id
                < old.stage.request.as_ref().unwrap().request_id
        );
        let old_ref = old
            .stage
            .receipt
            .as_ref()
            .unwrap()
            .record_ref
            .clone()
            .unwrap();
        let new_ref = new
            .stage
            .receipt
            .as_ref()
            .unwrap()
            .record_ref
            .clone()
            .unwrap();
        assert_ne!(
            old_ref, new_ref,
            "verified-at timestamps must distinguish actual import records"
        );
        (name, old_ref, new_ref)
    });
    let query = ProgressQuery {
        contract: CONTRACT.into(),
        authority_id: "authority".into(),
        batch_ref: f.d.f.batch.batch_ref.clone(),
        now_unix_ms: 12,
        max_age_ms: 240000,
    };
    let budget = crate::coordination::native::EffectBudget::new(
        std::time::Instant::now() + Duration::from_secs(3),
        Arc::new(AtomicBool::new(false)),
    )
    .unwrap();
    store::read_trace::reset();
    let projection = f.d.f.engine.controller_projection(&query, &budget).unwrap();
    let counts = store::read_trace::counts();
    assert_eq!(projection.progress().rows.len(), 4);
    assert_eq!(counts.projection_sorts, 1);
    assert_eq!(counts.loader_replays, 1);
    assert_eq!(counts.decoded_frames, frames);
    for (name, old, latest) in expected {
        let semantics = projection.semantics(&who(name)).unwrap();
        assert!(semantics.evidence.contains(&latest));
        assert!(!semantics.evidence.contains(&old));
        assert!(
            semantics.evidence.windows(2).all(|pair| pair[0] < pair[1]),
            "sorted, deduplicated output ordering is unchanged"
        );
    }
}

struct ControllerJournal<'a>(&'a DiskInventory);
impl ControllerJournal<'_> {
    fn mutate(
        &self,
        engine: &mut NativeCoordination,
        budget: &crate::coordination::native::EffectBudget,
        call: impl FnOnce(
            &mut NativeCoordination,
            &OwnedIo<'_, storage::SystemEvidenceIo>,
        ) -> NativeResult<MutationReport>,
    ) -> NativeResult<MutationReport> {
        let io = OwnedIo {
            disk: self.0,
            inner: &storage::SystemEvidenceIo,
            active: RefCell::new(None),
        };
        let _diagnostic = self.0.backend.diagnostic_scope();
        let started = std::time::Instant::now();
        let result = call(engine, &io);
        self.0
            .backend
            .initial_span("native_call", started, result.is_ok());
        let started = std::time::Instant::now();
        let guard = budget.guard(&self.0.root);
        self.0
            .backend
            .initial_span("accounting_guard", started, guard.is_ok());
        let guard = guard.map_err(|_| Error::new(Reason::StorageUncertain))?;
        let started = std::time::Instant::now();
        let owned = self.0.evidence();
        self.0
            .backend
            .initial_span("accounting_read", started, owned.is_ok());
        let mut owned = owned.map_err(|_| Error::new(Reason::StorageUncertain))?;
        owned["budget"] = counts(engine.caller().budget.inventory(&guard).unwrap());
        let started = std::time::Instant::now();
        let saved = self.0.save_checked(&owned);
        self.0
            .backend
            .initial_span("accounting_save", started, saved.is_ok());
        saved.map_err(|_| Error::new(Reason::StorageUncertain))?;
        let started = std::time::Instant::now();
        let checked = budget.check();
        self.0
            .backend
            .initial_span("accounting_postcheck", started, checked.is_ok());
        checked.map_err(|_| Error::new(Reason::StorageUncertain))?;
        result
    }
}
impl crate::team_controller::CoordinationPort for ControllerJournal<'_> {
    fn service_current(
        &mut self,
        engine: &mut NativeCoordination,
        request: &Request,
        grant: SemanticAuthorization<'_>,
        clock: &dyn crate::coordination::native::SemanticClock,
        budget: &crate::coordination::native::EffectBudget,
    ) -> NativeResult<MutationReport> {
        let context = engine.controller_semantic_context(request, grant, clock, budget)?;
        let result = self.mutate(engine, budget, |engine, io| {
            engine.controller_service_current_with(request, grant, &context, budget, io)
        })?;
        // mutate() includes the REAL independent witness budget checkpoint.
        context
            .postcheck(budget)
            .map_err(|_| Error::new(Reason::ReviewBlocked))?;
        Ok(result)
    }
    fn service(
        &mut self,
        engine: &mut NativeCoordination,
        request: &Request,
        grant: SemanticAuthorization<'_>,
        budget: &crate::coordination::native::EffectBudget,
    ) -> NativeResult<MutationReport> {
        self.mutate(engine, budget, |engine, io| {
            engine.controller_service_with(request, grant, budget, io)
        })
    }
    fn apply(
        &mut self,
        engine: &mut NativeCoordination,
        raw: &[u8],
        budget: &crate::coordination::native::EffectBudget,
    ) -> NativeResult<MutationReport> {
        let mut diagnostic = self.0.backend.initial_diagnostic(raw, budget);
        let result = self.mutate(engine, budget, |engine, io| {
            engine.controller_apply_with(raw, budget, io)
        });
        if let Some(diagnostic) = diagnostic.as_mut() {
            diagnostic.finish(&result);
        }
        result
    }
    fn import(
        &mut self,
        engine: &mut NativeCoordination,
        header: ImportHeader,
        evidence: &VerifiedNativeEvidence,
        budget: &crate::coordination::native::EffectBudget,
    ) -> NativeResult<MutationReport> {
        self.mutate(engine, budget, |engine, io| {
            let started = std::time::Instant::now();
            let result = engine.controller_import_with(header, evidence, budget, io);
            if evidence.record()["receipt"]["outcome"] == "rejected" {
                eprintln!(
                    "K_REJECTED_RESERVE_IMPORT elapsed_ms={} result={:?}",
                    started.elapsed().as_millis(),
                    result
                        .as_ref()
                        .map(|r| (&r.durability, &r.receipt.outcome))
                        .map_err(|e| &e.reason)
                );
            }
            result
        })
    }
}

/// Controller fixtures retain the real Flow journal, native verifier, selected
/// sources and durable inventory. Only the exact consent capability is replaced.
struct ControllerConsent {
    request: Value,
    identity: crate::coordination::native::ConsentIdentity,
    generation: crate::coordination::native::ConsentGeneration,
    expires: u64,
}
impl AdmissionConsent for ControllerConsent {
    fn controller_identity(&self) -> crate::Result<&crate::coordination::native::ConsentIdentity> {
        Ok(&self.identity)
    }
    fn authorize(
        &self,
        profile: &NativeProfile,
        request: &Value,
        revision: u64,
        selection: &Selection,
        now: u64,
    ) -> crate::Result<()> {
        require(
            request == &self.request
                && now >= 10
                && now < self.expires
                && request["payload"]["assignment_revision"] == revision
                && request["payload"]["context_sha256"] == selection.context_ref.sha256
                && profile.selected_request("admit", request["request_id"].as_str().unwrap())
                    == Some(request),
            "controller_fixture_consent",
        )
    }
    fn controller_snapshot(
        &self,
        profile: &NativeProfile,
        request: &Value,
        revision: u64,
        selection: &Selection,
        now: u64,
    ) -> crate::Result<crate::coordination::native::ConsentSnapshot> {
        crate::coordination::native::ConsentSnapshot::capture(
            self,
            crate::coordination::native::ConsentBinding {
                profile,
                request,
                revision,
                selection,
                checked_at: now,
            },
            10,
            self.expires,
            &self.generation,
        )
    }
}
struct ControllerHost {
    epoch: crate::coordination::native::ControllerSelectionGeneration,
    base: Box<dyn CoordinationHost>,
    consent: ControllerConsent,
    clock: Rc<Cell<u64>>,
    advance: Rc<Cell<Option<u64>>>,
    revoke: Rc<Cell<bool>>,
    switch: Rc<Cell<bool>>,
    use_b: Cell<bool>,
    source_b: Sources,
}
impl CoordinationHost for ControllerHost {
    fn settlement_read_authority(&self) -> crate::Result<Rc<Cell<bool>>> {
        self.base.settlement_read_authority()
    }
    fn controller_retire_semantic_selection(&self) {
        self.epoch.invalidate();
        self.base.controller_retire_semantic_selection();
    }
    fn controller_semantic_selection_snapshot(
        &self,
        b: crate::coordination::native::SemanticSelectionBinding<'_>,
    ) -> crate::Result<crate::coordination::native::ControllerSelectionSnapshot> {
        self.epoch.capture_semantic(b)
    }
    fn controller_linked_selection_snapshot(
        &self,
        binding: crate::coordination::native::LinkedSelectionBinding<'_>,
    ) -> crate::Result<crate::coordination::native::ControllerSelectionSnapshot> {
        self.epoch.capture_linked(binding)
    }
    fn controller_selection_snapshot(
        &self,
        b: crate::coordination::native::SelectionBinding<'_>,
    ) -> crate::Result<crate::coordination::native::ControllerSelectionSnapshot> {
        self.epoch.capture(b)
    }
    fn receipt_response_bound(
        &self,
        p: &NativeProfile,
        r: &Value,
    ) -> crate::Result<ReceiptResponseBound> {
        self.base.receipt_response_bound(p, r)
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
    fn selected_profile(&self, c: &Control, r: &ExactRef) -> crate::Result<&NativeProfile> {
        let profile = self.base.selected_profile(c, r)?;
        if self.switch.replace(false) {
            self.epoch.invalidate();
            self.use_b.set(true);
        }
        Ok(profile)
    }
    fn admission_consent(&self, _: &Caller, _: u64) -> crate::Result<&dyn AdmissionConsent> {
        Ok(&self.consent)
    }
    fn sources(&self, c: &Caller, rev: u64, now: u64) -> crate::Result<SelectedSources<'_>> {
        if self.use_b.get() && *c == self.source_b.caller && rev == self.source_b.revision {
            return Ok(SelectedSources {
                resolver: &self.source_b.resolver,
                resolved: &self.source_b.resolved,
                check: &self.source_b.check,
            });
        }
        let live = self.base.sources(c, rev, now)?;
        if let Some(now) = self.advance.take() {
            self.clock.set(now);
        }
        if self.revoke.replace(false) {
            self.consent.generation.invalidate();
        }
        Ok(live)
    }
    fn import_profile(&self, m: &ImportMetadata) -> crate::Result<&NativeProfile> {
        self.base.import_profile(m)
    }
    fn result_store(&self, h: &ImportHeader) -> crate::Result<&RefCell<ArtifactStore>> {
        self.base.result_store(h)
    }
}

impl Flow {
    fn controller_admission(
        &mut self,
        expires: u64,
    ) -> (Rc<Cell<u64>>, Rc<Cell<Option<u64>>>, Rc<Cell<bool>>) {
        self.controller_admission_switch(expires, Rc::new(Cell::new(false)))
    }
    fn controller_admission_switch(
        &mut self,
        expires: u64,
        switch: Rc<Cell<bool>>,
    ) -> (Rc<Cell<u64>>, Rc<Cell<Option<u64>>>, Rc<Cell<bool>>) {
        self.controller_admission_readers(expires, switch, None)
    }
    fn controller_admission_readers(
        &mut self,
        expires: u64,
        switch: Rc<Cell<bool>>,
        readers: Option<&mut Vec<Arc<crate::team_controller::ReaderDeadline>>>,
    ) -> (Rc<Cell<u64>>, Rc<Cell<Option<u64>>>, Rc<Cell<bool>>) {
        self.d
            .f
            .engine
            .caller()
            .host
            .controller_retire_semantic_selection();
        let vectors: Value =
            serde_json::from_str(include_str!("../../../../pilot-contract-v1-vectors.json"))
                .unwrap();
        let path = self.d.f.dir.path().join("runtime-a.json");
        let mut runtime = read_owned(&path).unwrap();
        let slot = self.state().slot(&who("a")).unwrap().clone();
        let source = self
            .d
            .f
            .engine
            .caller()
            .host
            .sources(&who("a"), slot.revision, 10)
            .unwrap();
        let mut request = vectors["chain"]["admit_request"].clone();
        request["caller"] = json!(who("a"));
        request["request_id"] = json!("admit-a");
        request["payload"]["reservation_ref"] = runtime["observation"]["reservation_ref"].clone();
        request["payload"]["assignment_revision"] = json!(slot.revision);
        for key in ["context_utf8", "context_sha256", "inputs", "inputs_sha256"] {
            request["payload"][key] = source.resolved.packet()[key].clone();
        }
        request["payload"]["policy"] = policy(roots(self.d.f.dir.path(), "a"));
        runtime["admit_request"] = request.clone();
        // Select request DATA only. No receipt, observation or result is created.
        write_owned(&path, &runtime);
        self.install_readers(readers);
        let replacement = NativeCoordination::provision(dummy_caller(&self.d));
        let mut caller = std::mem::replace(&mut self.d.f.engine, replacement).into_caller();
        let clock = Rc::new(Cell::new(10));
        let advance = Rc::new(Cell::new(None));
        let revoke = Rc::new(Cell::new(false));
        caller.host.map_inner(|base| {
            Box::new(ControllerHost {
                epoch: crate::coordination::native::ControllerSelectionGeneration::new(),
                base,
                consent: ControllerConsent {
                    request,
                    identity: crate::coordination::native::ConsentIdentity::controlled(),
                    generation: crate::coordination::native::ConsentGeneration::controlled(),
                    expires,
                },
                clock: clock.clone(),
                advance: advance.clone(),
                revoke: revoke.clone(),
                switch,
                use_b: Cell::new(false),
                source_b: selected(
                    self.d.f.dir.path(),
                    "a",
                    &read_owned(&self.d.f.dir.path().join("flow-plans.json")).unwrap()["a"],
                ),
            })
        });
        self.d.f.engine = NativeCoordination::provision(caller);
        (clock, advance, revoke)
    }
}

#[test]
fn controller_current_admission_uses_verified_reservation_and_callback_final_horizons() {
    use crate::coordination::native::EffectBudget;
    for (expires, advance_to, revoke) in [
        (20, 19, false),
        (20, 20, false),
        (500000, 240011, false),
        (20, 10, true),
    ] {
        let mut f = Flow::new();
        f.d.initialize();
        f.declare("c");
        f.declare("a");
        f.reserve("c");
        f.reserve("a");
        let (clock, advance, revocation) = f.controller_admission(expires);
        f.prepare("a", PilotOperation::Admit, 10);
        let h = store::load(f.d.f.engine.caller()).unwrap();
        let prepared = h.entries["prepare-admit-a"]
            .stage
            .receipt
            .as_ref()
            .unwrap()
            .record_ref
            .clone()
            .unwrap();
        advance.set(Some(advance_to));
        revocation.set(revoke);
        let budget = EffectBudget::new(
            std::time::Instant::now() + Duration::from_secs(3),
            Arc::new(AtomicBool::new(false)),
        )
        .unwrap();
        let current =
            f.d.f
                .engine
                .controller_current_effect("prepare-admit-a", &prepared, 10, &budget);
        if revoke {
            assert!(
                current.is_err(),
                "source callback revoked the actual consent issuer"
            );
        } else {
            let current = current.unwrap();
            assert_eq!(
                current.check(clock.get(), &budget).is_ok(),
                advance_to == 19
            );
        }
        let state = f.state();
        assert!(state.slot(&who("a")).unwrap().facts.admission.is_none());
        assert!(state.slot(&who("a")).unwrap().facts.reservation.is_some());
    }
}

#[test]
fn controller_selection_epoch_closes_before_source_replacement_inside_final_callback() {
    for mutate_during_validation in [false, true] {
        let mut f = Flow::new();
        f.d.initialize();
        f.declare("c");
        f.declare("a");
        f.reserve("c");
        f.reserve("a");
        let switch = Rc::new(Cell::new(false));
        f.controller_admission_switch(1000, switch.clone());
        f.prepare("a", PilotOperation::Admit, 10);
        let h = store::load(f.d.f.engine.caller()).unwrap();
        let prepared = h.entries["prepare-admit-a"]
            .stage
            .receipt
            .as_ref()
            .unwrap()
            .record_ref
            .as_ref()
            .unwrap();
        let budget = crate::coordination::native::EffectBudget::new(
            std::time::Instant::now() + Duration::from_secs(3),
            Arc::new(AtomicBool::new(false)),
        )
        .unwrap();
        let profile =
            f.d.f
                .engine
                .caller()
                .host
                .profile(&f.d.f.pins[0].profile_ref)
                .unwrap();
        let issuer =
            f.d.f
                .engine
                .caller()
                .host
                .admission_consent(&who("a"), 1)
                .unwrap()
                .controller_identity()
                .unwrap();
        switch.set(mutate_during_validation);
        let current =
            f.d.f
                .engine
                .controller_current_effect("prepare-admit-a", prepared, 10, &budget);
        if mutate_during_validation {
            assert!(
                current.is_err(),
                "same profile and issuer must not hide a selected-source change"
            );
        } else {
            let current = current.unwrap();
            current.check(10, &budget).unwrap();
            switch.set(true);
            f.d.f
                .engine
                .caller()
                .host
                .selected_profile(
                    &Control::PrepareEffect(current.effect().clone()),
                    &f.d.f.pins[0].profile_ref,
                )
                .unwrap();
            assert!(
                current.check(10, &budget).is_err(),
                "post-return epoch invalidation must block invocation"
            );
        }
        assert!(std::ptr::eq(
            profile,
            f.d.f
                .engine
                .caller()
                .host
                .profile(&f.d.f.pins[0].profile_ref)
                .unwrap()
        ));
        assert!(std::ptr::eq(
            issuer,
            f.d.f
                .engine
                .caller()
                .host
                .admission_consent(&who("a"), 1)
                .unwrap()
                .controller_identity()
                .unwrap()
        ));
    }
}

#[test]
fn controller_actual_t_claim_uses_verified_k_projection_and_live_only_secret() {
    for positive in [false, true] {
        let mut f = Flow::new();
        // A small compiled ControlledProducer is the ACTUAL selected native child,
        // not a Rust test-harness stdout protocol or installed executable.
        let source = f.d.f.dir.path().join("controlled-producer.c");
        fs::write(&source, crate::team_controller::CONTROLLED_PRODUCER_SOURCE).unwrap();
        assert!(
            std::process::Command::new("/usr/bin/cc")
                .args(["-O1", "-o"])
                .arg(f.d.f.dir.path().join("djinn-a"))
                .arg(&source)
                .status()
                .unwrap()
                .success()
        );
        f.selected_worker_builds.insert(
            "a".into(),
            ExactRef {
                id: "controlled-build".into(),
                sha256: codec::bytes_hash(&fs::read(f.d.f.dir.path().join("djinn-a")).unwrap()),
            },
        );
        let mut pins = f.d.f.pins.clone();
        pins[0].profile_ref = serde_json::from_value(
            runtime_profile_with_reader(
                f.d.f.dir.path(),
                f.d.f.engine.caller().workspace.clone(),
                "a",
                controlled_producer(),
                f.selected_worker_builds.get("a").cloned(),
                |reader| reader,
            )
            .profile_ref()
            .clone(),
        )
        .unwrap();
        let replacement = NativeCoordination::provision(dummy_caller(&f.d));
        let mut caller = std::mem::replace(&mut f.d.f.engine, replacement).into_caller();
        let batch = SelectedBatchAuthority::provision(
            f.d.f.batch.batch.clone(),
            f.d.f.batch.vector.clone(),
            f.d.f.batch.batch_ref.clone(),
            pins.clone(),
            &Approval,
        )
        .unwrap();
        caller.batches = vec![batch.clone()];
        f.d.f.pins = pins;
        f.d.f.batch = batch;
        f.d.f.engine = NativeCoordination::provision(caller);
        let mut catalog = f.d.disk.catalog().unwrap();
        catalog["batches"][0]["pins"] = json!(f.d.f.pins.iter().map(|p| json!({"owner_ref":p.owner_ref,"ticket_revision":p.ticket_revision,"scope_ref":p.scope_ref,"profile_ref":p.profile_ref})).collect::<Vec<_>>());
        write_owned(&f.d.disk.directory.join("catalog.json"), &catalog);
        let mut inventory = f.d.disk.evidence().unwrap();
        inventory["catalog_sha256"] = json!(codec::bytes_hash(&encode(&catalog).unwrap()));
        f.d.disk.save(&inventory);
        f.install();
        f.d.initialize();
        f.declare("c");
        f.declare("a");
        f.reserve("c");
        f.reserve("a");
        let mut readers = vec![];
        f.controller_admission_readers(1000, Rc::new(Cell::new(false)), Some(&mut readers));
        f.prepare("a", PilotOperation::Admit, 10);
        let h = store::load(f.d.f.engine.caller()).unwrap();
        let prepared = h.entries["prepare-admit-a"]
            .stage
            .receipt
            .as_ref()
            .unwrap()
            .record_ref
            .as_ref()
            .unwrap();
        let publication = if positive {
            use std::os::unix::fs::OpenOptionsExt;
            let path = f.d.f.dir.path().join("runtime-a.json");
            let mut state = read_owned(&path).unwrap();
            let vectors: Value =
                serde_json::from_str(include_str!("../../../../pilot-contract-v1-vectors.json"))
                    .unwrap();
            let request = &state["admit_request"];
            let mut receipt = vectors["chain"]["admit_receipt"].clone();
            receipt["caller"] = request["caller"].clone();
            receipt["request_id"] = request["request_id"].clone();
            receipt["request_sha256"] = json!(codec::structured_hash("admit", request).unwrap());
            for key in ["reservation_ref", "context_sha256", "inputs_sha256"] {
                receipt["facts"][key] = request["payload"][key].clone();
            }
            for key in ["native_session_id", "native_task_id"] {
                receipt["facts"][key] = state["reserve_receipt"]["facts"][key].clone();
            }
            receipt["facts"]["execution_id"] = json!("controlled-execution-a");
            receipt["facts"]["policy_sha256"] =
                json!(codec::structured_hash("policy", &request["payload"]["policy"]).unwrap());
            let mut observation = vectors["chain"]["lookup_running"]["current"].clone();
            observation["caller"] = request["caller"].clone();
            observation["admission_ref"] =
                crate::coordination::wire::receipt_ref(&receipt).unwrap();
            for key in [
                "reservation_ref",
                "execution_id",
                "native_session_id",
                "native_task_id",
            ] {
                observation[key] = receipt["facts"][key].clone();
            }
            observation["observed_at_unix_ms"] = json!(10);
            state["admit_receipt"] = receipt;
            state["observation"] = observation;
            validate_runtime_publication(&state).unwrap();
            Some((
                fs::OpenOptions::new()
                    .write(true)
                    .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
                    .open(path)
                    .unwrap(),
                encode(&state).unwrap(),
            ))
        } else {
            None
        };
        crate::team_controller::exercise_native_claim(
            f.d.f.dir.path(),
            &mut f.d.f.engine,
            ProgressQuery {
                contract: CONTRACT.into(),
                authority_id: "authority".into(),
                batch_ref: f.d.f.batch.batch_ref.clone(),
                now_unix_ms: 10,
                max_age_ms: 240000,
            },
            ("prepare-admit-a", prepared),
            &readers[0],
            publication,
            &mut ControllerJournal(&f.d.disk),
        );
        // Actual selected Runtime reads share one deadline, not a renewed allowance
        // per verifier lookup/inspect. Expiry rejects even a valid historical read.
        readers[0].controlled_enroll(std::time::Instant::now() - Duration::from_millis(1));
        let profile =
            f.d.f
                .engine
                .caller()
                .host
                .profile(&f.d.f.pins[0].profile_ref)
                .unwrap();
        let request = profile.selected_request("reserve", "reserve-a").unwrap();
        assert!(
            NativeVerifier
                .verify(
                    profile,
                    ProofSelector::decode(
                        &encode(&json!({"kind":"receipt","request":request})).unwrap()
                    )
                    .unwrap(),
                    10
                )
                .is_err()
        );
    }
}

#[test]
fn controller_unknown_keeps_execution_fences_but_allows_current_historical_cancel_preparation() {
    use crate::coordination::native::EffectBudget;
    let mut f = Flow::new();
    f.d.initialize();
    f.declare("c");
    f.reserve("c");
    let path = f.d.f.dir.path().join("runtime-c.json");
    let mut runtime = read_owned(&path).unwrap();
    let cancellation = json!({"contract":codec::CONTRACT,"operation":"cancel","caller":who("c"),"request_id":"cancel-c", "payload":{"reservation_ref":runtime["observation"]["reservation_ref"],"execution_id":null}});
    runtime["cancel_request"] = cancellation.clone();
    write_owned(&path, &runtime);
    f.install();
    let unknown = f.apply(
        "unknown-before-cleanup",
        Control::MarkUnknown(MarkUnknown {
            caller: who("c"),
            assignment_revision: 1,
            reason: UnknownReason::StopUnconfirmed,
        }),
        300000,
    );
    assert_eq!(unknown.receipt.outcome, Outcome::Recorded);
    let sha = codec::structured_hash("cancel", &cancellation).unwrap();
    let cleanup = f.apply(
        "cleanup-preparation",
        Control::PrepareEffect(PrepareEffect {
            caller: who("c"),
            assignment_revision: 1,
            operation: PilotOperation::Cancel,
            request_ref: ExactRef {
                id: "cancel-c".into(),
                sha256: sha.clone(),
            },
            request_sha256: sha,
        }),
        300000,
    );
    assert_eq!(
        cleanup.receipt.outcome,
        Outcome::Recorded,
        "{:?}",
        cleanup.receipt.reason
    );
    let budget = EffectBudget::new(
        std::time::Instant::now() + Duration::from_secs(3),
        Arc::new(AtomicBool::new(false)),
    )
    .unwrap();
    let metadata =
        f.d.f
            .engine
            .controller_current_effect(
                "cleanup-preparation",
                cleanup.receipt.record_ref.as_ref().unwrap(),
                300000,
                &budget,
            )
            .unwrap();
    metadata.check(300001, &budget).unwrap();
    crate::team_controller::exercise_current_cancel(
        f.d.f.dir.path(),
        &f.d.f.engine,
        ProgressQuery {
            contract: CONTRACT.into(),
            authority_id: "authority".into(),
            batch_ref: f.d.f.batch.batch_ref.clone(),
            now_unix_ms: 300000,
            max_age_ms: 240000,
        },
        "cleanup-preparation",
        cleanup.receipt.record_ref.as_ref().unwrap(),
    );
    let state = f.state();
    let slot = state.slot(&who("c")).unwrap();
    assert_eq!(slot.unknown, Some(UnknownReason::StopUnconfirmed));
    assert!(!slot.open() && !slot.usable_reservation() && !slot.terminal());
    assert!(
        slot.facts.cancellation.is_none(),
        "preparation is not a cancel fact or invocation"
    );
    let reserve = &slot
        .effects
        .iter()
        .find(|e| e.operation == PilotOperation::Reserve)
        .unwrap();
    assert_eq!(
        state.effect_eligibility(reserve, &[], 300001),
        Err(Reason::NativeUnknown)
    );
}

#[test]
fn controller_authoritative_completion_wins_late_cancel_and_old_projection_cannot_publish() {
    let mut f = Flow::new();
    f.d.initialize();
    f.declare("c");
    f.declare("a");
    f.reserve("c");
    f.reserve("a");
    f.admit("a");
    let budget = crate::coordination::native::EffectBudget::new(
        std::time::Instant::now() + Duration::from_secs(3),
        Arc::new(AtomicBool::new(false)),
    )
    .unwrap();
    let query = ProgressQuery {
        contract: CONTRACT.into(),
        authority_id: "authority".into(),
        batch_ref: f.d.f.batch.batch_ref.clone(),
        now_unix_ms: 10,
        max_age_ms: 240000,
    };
    let before = f.d.f.engine.controller_projection(&query, &budget).unwrap();
    assert!(before.terminal(&who("a")) && !before.terminal(&who("c")));
    let path = f.d.f.dir.path().join("runtime-a.json");
    let mut state = read_owned(&path).unwrap();
    let cancel = json!({"contract":codec::CONTRACT,"operation":"cancel","caller":who("a"),"request_id":"cancel-a","payload":{"reservation_ref":state["observation"]["reservation_ref"],"execution_id":state["observation"]["execution_id"]}});
    state["cancel_request"] = cancel.clone();
    write_owned(&path, &state);
    f.install();
    let digest = codec::structured_hash("cancel", &cancel).unwrap();
    let late = f.apply(
        "late-cancel-preparation",
        Control::PrepareEffect(PrepareEffect {
            caller: who("a"),
            assignment_revision: 1,
            operation: PilotOperation::Cancel,
            request_ref: ExactRef {
                id: "cancel-a".into(),
                sha256: digest.clone(),
            },
            request_sha256: digest,
        }),
        10,
    );
    assert_eq!(late.receipt.outcome, Outcome::Rejected);
    let budget = crate::coordination::native::EffectBudget::new(
        std::time::Instant::now() + Duration::from_secs(3),
        Arc::new(AtomicBool::new(false)),
    )
    .unwrap();
    let after = f.d.f.engine.controller_projection(&query, &budget).unwrap();
    assert!(
        after.terminal(&who("a")),
        "late cancellation cannot replace actual verified completion"
    );
    let guard = budget.guard(f.d.f.dir.path()).unwrap();
    assert!(
        f.d.f
            .engine
            .controller_validate_projection(&before, &guard, &budget)
            .is_err(),
        "T publication must reject a projection captured before K's tip changed"
    );
    f.d.f
        .engine
        .controller_validate_projection(&after, &guard, &budget)
        .unwrap();
}

struct ReviewAuthority(Rc<Cell<bool>>);
impl SemanticAuthority for ReviewAuthority {
    fn authorize(&self, _: &Request) -> crate::Result<()> {
        require(self.0.get(), "controlled_review_revoked")
    }
}
struct EffectConsent(Vec<Value>);
impl AdmissionConsent for EffectConsent {
    fn authorize(
        &self,
        p: &NativeProfile,
        r: &Value,
        revision: u64,
        s: &Selection,
        _: u64,
    ) -> crate::Result<()> {
        require(
            self.0.contains(r)
                && r["payload"]["assignment_revision"] == revision
                && r["payload"]["context_sha256"] == s.context_ref.sha256
                && p.selected_request("admit", r["request_id"].as_str().unwrap()) == Some(r),
            "controlled_effect_consent",
        )
    }
}
struct FlowHost {
    epoch: crate::coordination::native::ControllerSelectionGeneration,
    profiles: Vec<(Caller, NativeProfile)>,
    sources: Vec<Sources>,
    stores: BTreeMap<String, Rc<RefCell<ArtifactStore>>>,
    consent: EffectConsent,
    authorized: Rc<Cell<bool>>,
}
impl CoordinationHost for FlowHost {
    fn settlement_read_authority(&self) -> crate::Result<Rc<Cell<bool>>> {
        Ok(self.authorized.clone())
    }
    fn controller_retire_semantic_selection(&self) {
        self.epoch.invalidate();
    }
    fn controller_semantic_selection_snapshot(
        &self,
        b: crate::coordination::native::SemanticSelectionBinding<'_>,
    ) -> crate::Result<crate::coordination::native::ControllerSelectionSnapshot> {
        self.epoch.capture_semantic(b)
    }
    fn controller_linked_selection_snapshot(
        &self,
        binding: crate::coordination::native::LinkedSelectionBinding<'_>,
    ) -> crate::Result<crate::coordination::native::ControllerSelectionSnapshot> {
        self.epoch.capture_linked(binding)
    }
    fn controller_selection_snapshot(
        &self,
        b: crate::coordination::native::SelectionBinding<'_>,
    ) -> crate::Result<crate::coordination::native::ControllerSelectionSnapshot> {
        // Registry vectors are immutable for this host's lifetime; install()
        // drops the entire old host (and invalidates all its snapshots).
        self.epoch.capture(b)
    }
    fn receipt_response_bound(
        &self,
        profile: &NativeProfile,
        request: &Value,
    ) -> crate::Result<ReceiptResponseBound> {
        controlled_producer().qualify(profile, request, self)
    }
    fn authorize_control(&self, _: &Request, _: &Control) -> crate::Result<()> {
        require(self.authorized.get(), "controlled_authority_revoked")
    }
    fn authorize_read(&self, _: &str) -> crate::Result<()> {
        require(self.authorized.get(), "controlled_authority_revoked")
    }
    fn profile(&self, r: &ExactRef) -> crate::Result<&NativeProfile> {
        self.profiles
            .iter()
            .find(|(_, p)| p.profile_ref() == &json!(r))
            .map(|(_, p)| p)
            .ok_or(crate::Error("controlled_profile"))
    }
    fn import_profile(&self, m: &ImportMetadata) -> crate::Result<&NativeProfile> {
        let (caller, p) = self
            .profiles
            .iter()
            .find(|(c, p)| *c == m.header.caller && p.profile_ref() == &json!(m.header.profile_ref))
            .ok_or(crate::Error("controlled_import_profile"))?;
        let selected = if m.proof_selector["kind"] == "receipt" {
            &m.proof_selector["request"]["caller"]
        } else {
            &m.proof_selector["selector"]["caller"]
        };
        require(*selected == json!(caller), "controlled_import_caller")?;
        Ok(p)
    }
    fn sources(&self, c: &Caller, revision: u64, _: u64) -> crate::Result<SelectedSources<'_>> {
        let s = self
            .sources
            .iter()
            .find(|s| s.caller == *c && s.revision == revision)
            .ok_or(crate::Error("controlled_sources"))?;
        Ok(SelectedSources {
            resolver: &s.resolver,
            resolved: &s.resolved,
            check: &s.check,
        })
    }
    fn admission_consent(&self, _: &Caller, _: u64) -> crate::Result<&dyn AdmissionConsent> {
        Ok(&self.consent)
    }
    fn result_store(&self, h: &ImportHeader) -> crate::Result<&RefCell<ArtifactStore>> {
        self.stores
            .get(&h.caller.assignment_id)
            .map(|s| s.as_ref())
            .ok_or(crate::Error("controlled_result_store"))
    }
}
impl ReceiptBoundAuthority for FlowHost {
    fn approve_receipt_producer(
        &self,
        profile: &NativeProfile,
        _: &Value,
        producer: &ReceiptResponseProducer,
    ) -> crate::Result<()> {
        require(
            producer.same_source(&controlled_producer())
                && self.profiles.iter().any(|(_, p)| std::ptr::eq(p, profile)),
            "controlled_response_source",
        )
    }
}
struct Flow {
    d: DurableFixture,
    stores: BTreeMap<String, Rc<RefCell<ArtifactStore>>>,
    allowed: Rc<Cell<bool>>,
    selected_worker_builds: BTreeMap<String, ExactRef>,
}
struct Grants {
    contribution: TrustedContributionReview,
    review: TrustedIndependentReview,
    human: TrustedHumanDecision,
    owner: TrustedRunOwner,
}
struct FlowOwnership(DiskInventory, crate::scope_guard::ScopePin);
impl RawInventoryHost for FlowOwnership {
    fn validate_owned(
        &self,
        r: &RawOwnershipRequirement<'_>,
    ) -> crate::Result<native_sources::artifacts::OwnedArtifactStore> {
        self.1.check()?;
        let catalog = self.0.catalog()?;
        let evidence = self.0.evidence()?;
        verify_raw(&self.0, &catalog, &evidence)?;
        let selected = catalog["raw_selections"]
            .as_array()
            .and_then(|a| {
                a.iter()
                    .find(|s| s["directory"].as_str() == r.directory.to_str())
            })
            .ok_or(crate::Error("owner_unknown_raw_directory"))?;
        let published = evidence["raw_publications"]
            .as_array()
            .and_then(|a| a.iter().find(|p| p["leaf"]["relative"] == selected["leaf"]))
            .ok_or(crate::Error("owner_raw_unpublished"))?;
        require(
            r.root == self.0.root
                && json!(r.workspace) == catalog["workspace"]
                && r.authority_id == catalog["authority_id"]
                && *r.root_identity == catalog["root_identity"]
                && *r.directory_identity == selected["directory_identity"]
                && json!(r.history_tip) == evidence["tip"]
                && counts(r.inventory) == evidence["budget"]
                && r.leaves.len() == 1
                && json!(r.leaves[0].reference) == selected["reference"]
                && r.leaves[0].bytes as u64 == selected["bytes"]
                && r.leaves[0].file_identity == published["leaf"]["identity"]
                && r.leaves[0].committed
                && published["durable"] == true,
            "owner_raw_restoration",
        )?;
        native_sources::artifacts::OwnedArtifactStore::trusted_approve(r, &self.1)
    }
}
fn policy(roots: Vec<String>) -> Value {
    let vectors: Value =
        serde_json::from_str(include_str!("../../../../pilot-contract-v1-vectors.json")).unwrap();
    let mut p = vectors["chain"]["admit_request"]["payload"]["policy"].clone();
    p["read_roots"] = json!(roots);
    p["tools"] = json!(["read_file"]);
    p
}
fn roots(root: &Path, name: &str) -> Vec<String> {
    let mut paths = vec![root.join(name)];
    if name == "c" {
        for n in ["a", "b"] {
            paths.push(root.join(format!("state/coordination-native-v1/raw-flow-{n}")));
        }
    }
    if name == "d" {
        paths.push(root.join("state/coordination-native-v1/raw-flow-c"));
    }
    let mut roots: Vec<_> = paths
        .iter()
        .map(|p| p.to_str().unwrap().to_owned())
        .collect();
    roots.sort();
    roots
}
fn selected(root: &Path, name: &str, plan: &Value) -> Sources {
    selected_for(root, name, plan, &who(name))
}
fn selected_for(root: &Path, name: &str, plan: &Value, caller: &Caller) -> Sources {
    try_selected_for(root, name, plan, caller).unwrap()
}
fn try_selected_for(
    root: &Path,
    name: &str,
    plan: &Value,
    caller: &Caller,
) -> crate::Result<Sources> {
    selected_with_host(root, name, plan, caller, |host| host)
}
fn selected_with_host(
    root: &Path,
    name: &str,
    plan: &Value,
    caller: &Caller,
    wrap: impl FnOnce(Box<dyn SourceHost>) -> Box<dyn SourceHost>,
) -> crate::Result<Sources> {
    let roots = roots(root, name);
    let purpose = match name {
        "c" => native_sources::selection::Purpose::Compose,
        "d" => native_sources::selection::Purpose::Verify,
        _ => native_sources::selection::Purpose::Contribute,
    };
    let mut sources = vec![];
    let index = roots
        .iter()
        .position(|p| *p == root.join(name).to_str().unwrap())
        .unwrap();
    for (file, class) in [
        ("a", Class::Rule),
        ("b", Class::AcceptedContract),
        ("c", Class::Requirement),
    ] {
        let large = plan["large_rule"] == true && file == "a";
        sources.push(Source {
            reference: if large {
                ExactRef {
                    id: file.into(),
                    sha256: codec::bytes_hash("\\".repeat(25000).as_bytes()),
                }
            } else {
                rf(file)
            },
            root_index: index,
            path: file.into(),
            bytes: if large { 25000 } else { 1 },
            class,
            audiences: vec![purpose.clone()],
            allowed: true,
            current: true,
            applicability: Some(Applicability {
                reference: rf(file),
                valid_from: 0,
                valid_until: 1_000_000,
            }),
        });
    }
    let mut contributors = vec![];
    if name == "d" {
        for (file, class) in [("e", Class::Evidence), ("f", Class::Dependency)] {
            sources.push(Source {
                reference: rf(file),
                root_index: index,
                path: file.into(),
                bytes: 1,
                class,
                audiences: vec![purpose.clone()],
                allowed: true,
                current: true,
                applicability: None,
            });
        }
    }
    for producer in if name == "c" {
        vec!["a", "b"]
    } else if name == "d" {
        vec!["c"]
    } else {
        vec![]
    } {
        let chain = read_owned(&root.join(format!("runtime-{producer}.json"))).unwrap();
        let seal = &chain["result_seal"];
        let reference: ExactRef = serde_json::from_value(
            json!({"id":seal["result"]["id"],"sha256":seal["result"]["sha256"]}),
        )
        .unwrap_or_else(|error| panic!("sources {name}: {error:?}"));
        let directory = root.join(format!("state/coordination-native-v1/raw-flow-{producer}"));
        sources.push(Source {
            reference: reference.clone(),
            root_index: roots
                .iter()
                .position(|p| *p == directory.to_str().unwrap())
                .unwrap(),
            path: "0.raw".into(),
            bytes: seal["result"]["bytes"].as_u64().unwrap(),
            class: if name == "d" {
                Class::Candidate
            } else {
                Class::Contribution
            },
            audiences: vec![purpose.clone()],
            allowed: true,
            current: true,
            applicability: None,
        });
        contributors.push(reference);
    }
    contributors.sort();
    sources.sort_by(|a, b| (a.root_index, &a.path).cmp(&(b.root_index, &b.path)));
    let role = match name {
        "c" => RoleInputs::Compose { contributors },
        "d" => RoleInputs::Verify {
            candidate: contributors[0].clone(),
            producer_attempt_ids: vec!["a-1".into(), "b-1".into(), "c-1".into()],
            fresh_context: true,
        },
        _ => RoleInputs::Ordinary,
    };
    let private_trees = ["a", "b", "c", "d"]
        .map(|n| root.join(format!("store-{n}")).to_str().unwrap().to_owned())
        .into();
    let host = HostSelection {
        basis: rf("basis"),
        generation: rf(plan["generation"].as_str().unwrap_or("generation")),
        purpose,
        roots,
        private_trees,
        sources,
        actions: vec![Action::ReadFile],
        role,
        exclusions: vec![],
        applicability: if plan["rich"] == true {
            (0..253)
                .map(|i| Applicability {
                    reference: rf(&format!(
                        "{name}-app-{i:03}-{}",
                        "x".repeat(plan["governing_padding"].as_u64().unwrap_or(38) as usize)
                    )),
                    valid_from: 0,
                    valid_until: 1_000_000,
                })
                .collect()
        } else {
            vec![]
        },
        decisions: if plan["rich"] == true {
            (0..256)
                .map(|i| Applicability {
                    reference: rf(&format!(
                        "{name}-dec-{i:03}-{}",
                        "x".repeat(plan["governing_padding"].as_u64().unwrap_or(38) as usize)
                    )),
                    valid_from: 0,
                    valid_until: 1_000_000,
                })
                .collect()
        } else {
            vec![]
        },
    };
    let resolver = SourceResolver::provision(wrap(Box::new(SourcesHost(host))), 240000)?;
    let revision = plan["revision"].as_u64().unwrap();
    let (resolved, check) = resolver.resolve(
        caller,
        revision,
        plan["question"].as_str().unwrap(),
        plan["checked"].as_u64().unwrap(),
    )?;
    Ok(Sources {
        caller: caller.clone(),
        revision,
        resolver,
        resolved,
        check,
    })
}
impl Flow {
    fn prior_verifier_no_execution(&mut self) {
        self.linked_verifier_no_execution(false, |_, _, _| {});
    }
    fn linked_verifier_no_execution(
        &mut self,
        after_producers: bool,
        before_bind: impl FnMut(&mut Self, &SelectedBatchAuthority, &Value),
    ) {
        self.linked_verifier_phase(after_producers, false, before_bind);
    }
    /// Metadata-only fixture pause with the genuine rejected-reservation proof
    /// published, before the later bind/registry replacement can invalidate it.
    fn linked_verifier_before_bind(
        &mut self,
        after_producers: bool,
        before_bind: impl FnMut(&mut Self, &SelectedBatchAuthority, &Value),
    ) {
        self.linked_verifier_phase(after_producers, true, before_bind);
    }
    fn linked_verifier_phase(
        &mut self,
        after_producers: bool,
        stop_before_bind: bool,
        mut before_bind: impl FnMut(&mut Self, &SelectedBatchAuthority, &Value),
    ) {
        self.d
            .f
            .engine
            .caller()
            .host
            .controller_retire_semantic_selection();
        let final_batch = self.d.f.batch.clone();
        let final_pins = self.d.f.pins.clone();
        let mut prior_pins = final_pins.clone();
        prior_pins[3].role.caller.attempt_id = "d-0".into();
        let prior_caller = prior_pins[3].role.caller.clone();
        let mut vector = final_batch.vector.clone();
        vector.roles = prior_pins.iter().map(|p| p.role.clone()).collect();
        let mut batch = final_batch.batch.clone();
        batch.authorized_batch_vector_ref = ExactRef {
            id: "prior-vector".into(),
            sha256: c_hash(c::ReportingDomain::AuthorizedVector, &vector).unwrap(),
        };
        let reference = ExactRef {
            id: "prior-batch".into(),
            sha256: c_hash(c::ReportingDomain::Batch, &batch).unwrap(),
        };
        let prior = SelectedBatchAuthority::provision(
            batch,
            vector,
            reference,
            prior_pins.clone(),
            &Approval,
        )
        .unwrap();
        let replacement = NativeCoordination::provision(dummy_caller(&self.d));
        let mut caller = std::mem::replace(&mut self.d.f.engine, replacement).into_caller();
        caller.batches = vec![prior.clone(), final_batch.clone()];
        self.d.f.engine = NativeCoordination::provision(caller);
        let mut catalog = self.d.disk.catalog().unwrap();
        catalog["batches"]=json!([prior.clone(),final_batch.clone()].iter().map(|b|json!({"batch":b.batch,"vector":b.vector,"batch_ref":b.batch_ref,
            "pins":b.pins.iter().map(|p|json!({"owner_ref":p.owner_ref,"ticket_revision":p.ticket_revision,"scope_ref":p.scope_ref,"profile_ref":p.profile_ref})).collect::<Vec<_>>()})).collect::<Vec<_>>());
        write_owned(&self.d.disk.directory.join("catalog.json"), &catalog);
        let mut owned = self.d.disk.evidence().unwrap();
        owned["catalog_sha256"] = json!(codec::bytes_hash(&encode(&catalog).unwrap()));
        self.d.disk.save(&owned);
        let runtime = self.d.f.dir.path().join("runtime-d.json");
        let mut original = read_owned(&runtime).unwrap();
        let mut old = original.clone();
        old["reserve_request"]["caller"] = json!(prior_caller);
        old["reserve_request"]["request_id"] = json!("reserve-d-0");
        old["reserve_receipt"] = json!({"contract":codec::CONTRACT,"operation":"reserve","caller":prior_caller,"request_id":"reserve-d-0",
            "request_sha256":codec::structured_hash("reserve",&old["reserve_request"]).unwrap(),"authority_revision":1,"outcome":"rejected","reason":"controlled capacity refusal",
            "facts":{"execution_authorized":false,"execution_id":null,"reservation_ref":null}});
        old["observation"] = Value::Null;
        write_owned(&runtime, &old);
        self.d.f.batch = prior.clone();
        self.d.f.pins = prior_pins.clone();
        self.install();
        self.d.initialize();
        let p = &prior_pins[3];
        let declared = self.apply(
            "declare-prior-d",
            Control::DeclareSlot(Box::new(DeclareSlot {
                caller: prior_caller.clone(),
                purpose: types::Purpose::Verify,
                owner_ref: p.owner_ref.clone(),
                ticket_ref: p.role.task_ref.clone(),
                ticket_revision: p.ticket_revision,
                scope_ref: p.scope_ref.clone(),
                profile_ref: p.profile_ref.clone(),
                previous_attempt_id: None,
                selection: None,
            })),
            10,
        );
        assert_eq!(declared.receipt.outcome, Outcome::Recorded);
        if after_producers {
            for name in ["c", "a", "b"] {
                self.declare(name);
            }
            self.reserve("c");
            for name in ["a", "b"] {
                self.reserve(name);
                self.admit(name);
                assert_eq!(
                    self.consume(name, 10, &format!("consume-{name}"))
                        .receipt
                        .outcome,
                    Outcome::Recorded
                );
            }
            self.finalize("c");
            self.admit("c");
        }
        let sha = codec::structured_hash("reserve", &old["reserve_request"]).unwrap();
        let prepared = self.apply(
            "prepare-prior-d",
            Control::PrepareEffect(PrepareEffect {
                caller: prior_caller.clone(),
                assignment_revision: 1,
                operation: PilotOperation::Reserve,
                request_ref: ExactRef {
                    id: "reserve-d-0".into(),
                    sha256: sha.clone(),
                },
                request_sha256: sha,
            }),
            10,
        );
        assert_eq!(prepared.receipt.outcome, Outcome::Recorded);
        let profile = self
            .d
            .f
            .engine
            .caller()
            .host
            .profile(&p.profile_ref)
            .unwrap();
        let proof = NativeVerifier
            .verify(
                profile,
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
            expected_revision: self.revision(),
            at_unix_ms: 10,
            caller: prior_caller,
            assignment_revision: 1,
            source_manifest_ref: None,
            profile_ref: p.profile_ref.clone(),
        };
        assert_eq!(
            import(&mut self.d, header, &proof, &storage::SystemEvidenceIo)
                .unwrap()
                .receipt
                .outcome,
            Outcome::Recorded
        );
        drop(proof);
        before_bind(self, &final_batch, &original);
        if stop_before_bind {
            return;
        }
        self.d
            .f
            .engine
            .caller()
            .host
            .controller_retire_semantic_selection();
        self.d.f.batch = final_batch.clone();
        self.d.f.pins = final_pins;
        if self
            .state()
            .batch
            .as_ref()
            .is_none_or(|b| b.batch_ref != final_batch.batch_ref)
        {
            assert_eq!(
                self.apply(
                    "bind-final",
                    Control::BindBatch(BindBatch {
                        batch_ref: final_batch.batch_ref,
                        authorized_batch_vector_ref: final_batch.batch.authorized_batch_vector_ref,
                        previous_batch_ref: Some(prior.batch_ref),
                        freshness_ms: 240000
                    }),
                    10
                )
                .receipt
                .outcome,
                Outcome::Recorded
            );
        }
        if read_owned(&runtime).unwrap()["reserve_request"]["caller"]
            == json!(prior_pins[3].role.caller)
        {
            original["historical_receipts"] = json!([old["reserve_receipt"]]);
            write_owned(&runtime, &original);
        }
        self.install();
    }
    fn grants(&self) -> Grants {
        let guard = WorkspaceGuard::existing(self.d.f.dir.path(), Duration::ZERO).unwrap();
        let c = self.d.f.engine.caller();
        let batch = self.d.f.batch.batch_ref.clone();
        Grants {
            contribution: TrustedContributionReview::provision(
                &guard,
                c,
                batch.clone(),
                rf("contribution-reviewer"),
                Box::new(ReviewAuthority(self.allowed.clone())),
            )
            .unwrap(),
            review: TrustedIndependentReview::provision(
                &guard,
                c,
                batch.clone(),
                rf("independent-reviewer"),
                Box::new(ReviewAuthority(self.allowed.clone())),
            )
            .unwrap(),
            human: TrustedHumanDecision::provision(
                &guard,
                c,
                batch.clone(),
                rf("human"),
                Box::new(ReviewAuthority(self.allowed.clone())),
            )
            .unwrap(),
            owner: TrustedRunOwner::provision(
                &guard,
                c,
                batch,
                rf("run-owner"),
                Box::new(ReviewAuthority(self.allowed.clone())),
            )
            .unwrap(),
        }
    }
    fn review_request(&self, key: &str, decision: ReviewDecision, time: u64) -> Request {
        let state = self.state();
        req(
            key,
            self.revision(),
            time,
            Control::Verify(Box::new(Verify {
                candidate: state.candidate.unwrap(),
                verifier: service::binding(&self.state(), &who("d")).unwrap(),
                composition_vector_ref: self
                    .state()
                    .slot(&who("c"))
                    .unwrap()
                    .selection
                    .as_ref()
                    .unwrap()
                    .composition_vector_ref
                    .clone()
                    .unwrap(),
                decision,
                evidence_refs: vec![],
            })),
        )
    }
    fn human_request(
        &self,
        key: &str,
        decision: HumanDecision,
        support: Option<ExactRef>,
        time: u64,
    ) -> Request {
        req(
            key,
            self.revision(),
            time,
            Control::HumanDecision(Box::new(HumanReview {
                candidate: self.state().candidate.unwrap(),
                composition_vector_ref: self
                    .state()
                    .slot(&who("c"))
                    .unwrap()
                    .selection
                    .as_ref()
                    .unwrap()
                    .composition_vector_ref
                    .clone()
                    .unwrap(),
                supporting_verification_ref: support,
                decision,
                evidence_refs: vec![],
            })),
        )
    }
    fn pass_accept(&mut self, g: &Grants) -> (Request, Request) {
        let r = self.review_request("pass", ReviewDecision::Pass, 10);
        let pass = self
            .service(
                &r,
                SemanticAuthorization::Verify(&g.review),
                &storage::SystemEvidenceIo,
            )
            .unwrap();
        assert_eq!(pass.receipt.outcome, Outcome::Recorded);
        let h = self.human_request("accept", HumanDecision::Accept, pass.receipt.record_ref, 10);
        assert_eq!(
            self.service(
                &h,
                SemanticAuthorization::Human(&g.human),
                &storage::SystemEvidenceIo
            )
            .unwrap()
            .receipt
            .outcome,
            Outcome::Recorded
        );
        (r, h)
    }
    fn reopen(self) -> Self {
        let Self {
            d,
            stores,
            allowed,
            selected_worker_builds,
        } = self;
        drop(stores);
        drop(allowed);
        let mut d = d.reopen();
        let active = store::load(d.f.engine.caller())
            .unwrap()
            .state
            .batch
            .unwrap();
        d.f.batch = active.clone();
        d.f.pins = active.pins;
        let mut f = Self {
            d,
            stores: BTreeMap::new(),
            allowed: Rc::new(Cell::new(true)),
            selected_worker_builds,
        };
        let catalog = f.d.disk.catalog().unwrap();
        let evidence = f.d.disk.evidence().unwrap();
        let guard = WorkspaceGuard::existing(f.d.f.dir.path(), Duration::ZERO).unwrap();
        let caller = f.d.f.engine.caller();
        let h = store::load(caller).unwrap();
        let confirm = h
            .pending
            .as_ref()
            .map(|key| encode(&store::confirmation(&h.entries[key])).unwrap().len())
            .unwrap_or(0);
        f.d.disk
            .verify(
                &InventoryRequirement {
                    root: f.d.f.dir.path(),
                    workspace: &caller.workspace,
                    root_identity: &caller.root_identity,
                    authority_id: &caller.authority,
                    history_tip: h.tip.as_ref(),
                    journal_bytes: h.bytes,
                    journal_frames: h.frames,
                    reserved_bytes_floor: h.holds_bytes + confirm,
                    reserved_frames_floor: h.holds_frames + usize::from(h.pending.is_some()),
                    inert_temp_bytes: h.temp_bytes,
                    inert_temps: h.temps,
                },
                f.d.f.budget.inventory(&guard).unwrap(),
            )
            .unwrap();
        for selection in catalog["raw_selections"].as_array().unwrap() {
            let published = evidence["raw_publications"]
                .as_array()
                .unwrap()
                .iter()
                .find(|p| p["leaf"]["relative"] == selection["leaf"])
                .unwrap();
            let name = selection["directory"]
                .as_str()
                .unwrap()
                .rsplit('-')
                .next()
                .unwrap();
            let store = ArtifactStore::restore_owned(
                &guard,
                caller.workspace.clone(),
                "authority",
                &format!("flow-{name}"),
                catalog["root_identity"].clone(),
                selection["directory_identity"].clone(),
                vec![OwnedRawLeaf {
                    reference: serde_json::from_value(selection["reference"].clone()).unwrap(),
                    bytes: selection["bytes"].as_u64().unwrap() as usize,
                    file_identity: published["leaf"]["identity"].clone(),
                    committed: true,
                }],
                h.tip.as_ref().unwrap(),
                f.d.f.budget.clone(),
                &f.d.f.selected_domain.pin().unwrap(),
                &FlowOwnership(f.d.disk.clone(), f.d.f.selected_domain.pin().unwrap()),
            )
            .unwrap();
            f.stores.insert(name.into(), Rc::new(RefCell::new(store)));
        }
        drop(guard);
        f.install();
        f
    }
    fn new() -> Self {
        Self::from_durable(DurableFixture::new(false))
    }
    fn from_durable(mut d: DurableFixture) -> Self {
        install(&mut d, true);
        for name in ["c", "d"] {
            fs::create_dir(d.f.dir.path().join(name)).unwrap();
            for file in ["a", "b", "c"] {
                fs::write(d.f.dir.path().join(name).join(file), file).unwrap();
            }
        }
        for file in ["e", "f"] {
            fs::write(d.f.dir.path().join("d").join(file), file).unwrap();
        }
        let mut plans = json!({});
        for name in ["a", "b"] {
            plans[name] = json!({"revision":1,"checked":10,"question":"bounded controlled task"});
        }
        write_owned(&d.f.dir.path().join("flow-plans.json"), &plans);
        let replacement = NativeCoordination::provision(dummy_caller(&d));
        let mut caller = std::mem::replace(&mut d.f.engine, replacement).into_caller();
        let mut pins = d.f.pins.clone();
        for (i, name) in ["a", "b", "c", "d"].iter().enumerate() {
            pins[i].scope_ref = ExactRef {
                id: format!("scope-{name}"),
                sha256: codec::structured_hash("policy", &policy(roots(d.f.dir.path(), name)))
                    .unwrap(),
            };
        }
        let batch = SelectedBatchAuthority::provision(
            d.f.batch.batch.clone(),
            d.f.batch.vector.clone(),
            d.f.batch.batch_ref.clone(),
            pins.clone(),
            &Approval,
        )
        .unwrap();
        caller.batches = vec![batch.clone()];
        d.f.pins = pins;
        d.f.batch = batch;
        d.f.engine = NativeCoordination::provision(caller);
        let mut catalog = d.disk.catalog().unwrap();
        catalog["batches"] = json!([{"batch":d.f.batch.batch,"vector":d.f.batch.vector,"batch_ref":d.f.batch.batch_ref,
            "pins":d.f.pins.iter().map(|p|json!({"owner_ref":p.owner_ref,"ticket_revision":p.ticket_revision,"scope_ref":p.scope_ref,"profile_ref":p.profile_ref})).collect::<Vec<_>>()}]);
        catalog["raw_selections"] = json!([]);
        write_owned(&d.disk.directory.join("catalog.json"), &catalog);
        let mut e = d.disk.evidence().unwrap();
        e["catalog_sha256"] = json!(codec::bytes_hash(&encode(&catalog).unwrap()));
        e["raw_publications"] = json!([]);
        d.disk.save(&e);
        let mut f = Self {
            d,
            stores: BTreeMap::new(),
            allowed: Rc::new(Cell::new(true)),
            selected_worker_builds: BTreeMap::new(),
        };
        f.install();
        f
    }
    fn install(&mut self) {
        self.install_readers(None)
    }
    fn install_readers(
        &mut self,
        mut readers: Option<&mut Vec<Arc<crate::team_controller::ReaderDeadline>>>,
    ) {
        self.d
            .f
            .engine
            .caller()
            .host
            .controller_retire_semantic_selection();
        let plans = read_owned(&self.d.f.dir.path().join("flow-plans.json")).unwrap();
        let mut sources = vec![];
        for name in ["a", "b", "c", "d"] {
            if !plans[name].is_null() {
                sources.push(selected(self.d.f.dir.path(), name, &plans[name]));
            }
        }
        for s in &sources {
            let path = self
                .d
                .f
                .dir
                .path()
                .join(format!("runtime-{}.json", s.caller.assignment_id));
            let mut c = read_owned(&path).unwrap();
            c["source_manifest_ref"] = json!(s.resolved.manifest_ref());
            write_owned(&path, &c);
        }
        let workspace = self.d.f.engine.caller().workspace.clone();
        let profiles = ["a", "b", "c", "d"]
            .map(|n| {
                let chain =
                    read_owned(&self.d.f.dir.path().join(format!("runtime-{n}.json"))).unwrap();
                (
                    serde_json::from_value(chain["reserve_request"]["caller"].clone()).unwrap(),
                    if let Some(readers) = readers.as_mut() {
                        runtime_profile_with_reader(
                            self.d.f.dir.path(),
                            workspace.clone(),
                            n,
                            controlled_producer(),
                            self.selected_worker_builds.get(n).cloned(),
                            |inner| {
                                let (reader, proof) =
                                    crate::team_controller::controlled_reader(inner);
                                proof.controlled_enroll(
                                    std::time::Instant::now() + Duration::from_secs(3),
                                );
                                readers.push(proof);
                                reader
                            },
                        )
                    } else {
                        runtime_profile_with_reader(
                            self.d.f.dir.path(),
                            workspace.clone(),
                            n,
                            controlled_producer(),
                            self.selected_worker_builds.get(n).cloned(),
                            |reader| reader,
                        )
                    },
                )
            })
            .into();
        let requests = ["a", "b", "c", "d"]
            .iter()
            .filter_map(|n| {
                let c = read_owned(&self.d.f.dir.path().join(format!("runtime-{n}.json"))).unwrap();
                (!c["admit_request"].is_null()).then(|| c["admit_request"].clone())
            })
            .collect();
        let replacement = NativeCoordination::provision(dummy_caller(&self.d));
        let mut caller = std::mem::replace(&mut self.d.f.engine, replacement).into_caller();
        caller.host.replace_inner(Box::new(FlowHost {
            epoch: crate::coordination::native::ControllerSelectionGeneration::new(),
            profiles,
            sources,
            stores: self.stores.clone(),
            consent: EffectConsent(requests),
            authorized: self.d.f.authorized.clone(),
        }));
        self.d.f.engine = NativeCoordination::provision(caller);
    }
    fn revision(&self) -> u64 {
        self.d.disk.evidence().unwrap()["frames"]
            .as_array()
            .unwrap()
            .len() as u64
    }
    fn apply(&mut self, key: &str, control: Control, time: u64) -> MutationReport {
        let r = req(key, self.revision(), time, control);
        self.d.apply(&r)
    }
    fn state(&self) -> State {
        store::load(self.d.f.engine.caller()).unwrap().state
    }
    fn prepare(&mut self, name: &str, op: PilotOperation, time: u64) {
        let c = read_owned(&self.d.f.dir.path().join(format!("runtime-{name}.json"))).unwrap();
        let request = &c[format!("{}_request", op.name())];
        let sha = codec::structured_hash(op.name(), request).unwrap();
        let assignment_revision = self.state().slot(&who(name)).unwrap().revision;
        let report = self.apply(
            &format!("prepare-{}-{name}", op.name()),
            Control::PrepareEffect(PrepareEffect {
                caller: who(name),
                assignment_revision,
                operation: op,
                request_ref: ExactRef {
                    id: request["request_id"].as_str().unwrap().into(),
                    sha256: sha.clone(),
                },
                request_sha256: sha,
            }),
            time,
        );
        assert_eq!(
            report.receipt.outcome,
            Outcome::Recorded,
            "{name} {}: {:?}",
            op.name(),
            report.receipt.reason
        );
    }
    fn import(&mut self, name: &str, kind: &str, operation: &str, key: &str, time: u64) {
        let c = read_owned(&self.d.f.dir.path().join(format!("runtime-{name}.json"))).unwrap();
        let selector = if kind == "receipt" {
            json!({"kind":kind,"request":c[format!("{operation}_request")]})
        } else {
            json!({"kind":kind,"selector":{"contract":codec::CONTRACT,"caller":who(name),"reservation_ref":c["observation"]["reservation_ref"]}})
        };
        let profile = self
            .d
            .f
            .engine
            .caller()
            .host
            .profile(
                &self.d.f.pins[["a", "b", "c", "d"]
                    .iter()
                    .position(|n| *n == name)
                    .unwrap()]
                .profile_ref,
            )
            .unwrap();
        let e = NativeVerifier
            .verify(
                profile,
                ProofSelector::decode(&encode(&selector).unwrap()).unwrap(),
                time,
            )
            .unwrap();
        let h = ImportHeader {
            contract: CONTRACT.into(),
            authority_id: "authority".into(),
            request_id: key.into(),
            expected_revision: self.revision(),
            at_unix_ms: time,
            caller: who(name),
            assignment_revision: self.state().slot(&who(name)).unwrap().revision,
            source_manifest_ref: serde_json::from_value(c["source_manifest_ref"].clone()).unwrap(),
            profile_ref: self.d.f.pins[["a", "b", "c", "d"]
                .iter()
                .position(|n| *n == name)
                .unwrap()]
            .profile_ref
            .clone(),
        };
        let report = import(&mut self.d, h, &e, &storage::SystemEvidenceIo).unwrap();
        assert_eq!(
            report.receipt.outcome,
            Outcome::Recorded,
            "{key}: {:?}",
            report.receipt.reason
        );
    }
    fn reserve(&mut self, name: &str) {
        self.prepare(name, PilotOperation::Reserve, 10);
        self.import(
            name,
            "receipt",
            "reserve",
            &format!("reserve-import-{name}"),
            10,
        );
        self.import(
            name,
            "observation",
            "",
            &format!("reserved-observation-{name}"),
            10,
        );
    }
    fn declare(&mut self, name: &str) {
        let mut r = self.d.f.declare(name, self.revision(), 10);
        if name == "d"
            && self.state().slots.keys().any(|c| c.attempt_id == "d-0")
            && let Control::DeclareSlot(p) = &mut r.control
        {
            p.previous_attempt_id = Some("d-0".into());
        }
        assert_eq!(self.d.apply(&r).receipt.outcome, Outcome::Recorded);
    }
    fn admit(&mut self, name: &str) {
        self.d
            .f
            .engine
            .caller()
            .host
            .controller_retire_semantic_selection();
        let vectors: Value =
            serde_json::from_str(include_str!("../../../../pilot-contract-v1-vectors.json"))
                .unwrap();
        let path = self.d.f.dir.path().join(format!("runtime-{name}.json"));
        let mut c = read_owned(&path).unwrap();
        let slot = self.state().slot(&who(name)).unwrap().clone();
        let src = self
            .d
            .f
            .engine
            .caller()
            .host
            .sources(&who(name), slot.revision, 10)
            .unwrap();
        let mut request = vectors["chain"]["admit_request"].clone();
        request["caller"] = json!(who(name));
        request["request_id"] = json!(format!("admit-{name}"));
        request["payload"]["reservation_ref"] = c["observation"]["reservation_ref"].clone();
        request["payload"]["assignment_revision"] = json!(slot.revision);
        for k in ["context_utf8", "context_sha256", "inputs", "inputs_sha256"] {
            request["payload"][k] = src.resolved.packet()[k].clone();
        }
        request["payload"]["policy"] = policy(roots(self.d.f.dir.path(), name));
        c["admit_request"] = request.clone();
        write_owned(&path, &c);
        self.install();
        self.prepare(name, PilotOperation::Admit, 10);
        let mut receipt = vectors["chain"]["admit_receipt"].clone();
        receipt["caller"] = json!(who(name));
        receipt["request_id"] = request["request_id"].clone();
        receipt["request_sha256"] = json!(codec::structured_hash("admit", &request).unwrap());
        for k in ["reservation_ref", "context_sha256", "inputs_sha256"] {
            receipt["facts"][k] = request["payload"][k].clone();
        }
        receipt["facts"]["policy_sha256"] =
            json!(codec::structured_hash("policy", &request["payload"]["policy"]).unwrap());
        for k in ["native_session_id", "native_task_id"] {
            receipt["facts"][k] = c["reserve_receipt"]["facts"][k].clone();
        }
        receipt["facts"]["execution_id"] = json!(
            c["execution_id"]
                .as_str()
                .map(str::to_owned)
                .unwrap_or_else(|| format!("execution-{name}"))
        );
        let mut seal = vectors["chain"]["result_seal"].clone();
        seal["caller"] = json!(who(name));
        seal["reservation_ref"] = request["payload"]["reservation_ref"].clone();
        seal["admission_ref"] = crate::coordination::wire::receipt_ref(&receipt).unwrap();
        seal["request_sha256"] = receipt["request_sha256"].clone();
        for k in [
            "native_session_id",
            "native_task_id",
            "execution_id",
            "policy_sha256",
            "context_sha256",
            "inputs_sha256",
        ] {
            seal[k] = receipt["facts"][k].clone();
        }
        let body = format!("actual controlled raw result {name}");
        seal["result"] = json!({"id":format!("result-{name}"),"bytes":body.len(),"sha256":codec::bytes_hash(body.as_bytes())});
        let mut o = vectors["chain"]["lookup_completed"]["current"].clone();
        for k in [
            "caller",
            "reservation_ref",
            "admission_ref",
            "native_session_id",
            "native_task_id",
            "execution_id",
        ] {
            o[k] = seal[k].clone();
        }
        o["result_ref"] = crate::coordination::wire::seal_ref(&seal).unwrap();
        o["cancellation_ref"] = Value::Null;
        o["observed_at_unix_ms"] = json!(10);
        c["admit_receipt"] = receipt;
        c["result_seal"] = seal.clone();
        c["body"] = json!(body);
        c["observation"] = o;
        write_owned(&path, &c);
        let guard = WorkspaceGuard::existing(self.d.f.dir.path(), Duration::ZERO).unwrap();
        let reference: ExactRef = serde_json::from_value(
            json!({"id":seal["result"]["id"],"sha256":seal["result"]["sha256"]}),
        )
        .unwrap();
        let store = ArtifactStore::provision_guarded(
            &guard,
            self.d.f.engine.caller().workspace.clone(),
            &format!("flow-{name}"),
            vec![SelectedRaw {
                reference: reference.clone(),
                bytes: body.len(),
            }],
            self.d.f.budget.clone(),
            self.d.f.selected_domain.pin().unwrap(),
        )
        .unwrap();
        self.stores
            .insert(name.into(), Rc::new(RefCell::new(store)));
        let directory = format!("state/coordination-native-v1/raw-flow-{name}");
        let mut catalog = self.d.disk.catalog().unwrap();
        catalog["raw_selections"].as_array_mut().unwrap().push(json!({"directory":directory,
            "directory_identity":stamp(&self.d.f.dir.path().join(&directory)),"leaf":format!("{directory}/0.raw"),"reference":reference,"bytes":body.len()}));
        write_owned(&self.d.disk.directory.join("catalog.json"), &catalog);
        let mut e = self.d.disk.evidence().unwrap();
        e["catalog_sha256"] = json!(codec::bytes_hash(&encode(&catalog).unwrap()));
        e["budget"] = counts(self.d.f.budget.inventory(&guard).unwrap());
        self.d.disk.save(&e);
        drop(guard);
        self.install();
        self.import(
            name,
            "receipt",
            "admit",
            &format!("admit-import-{name}"),
            10,
        );
        self.import(
            name,
            "observation",
            "",
            &format!("terminal-import-{name}"),
            10,
        );
        self.import(name, "result", "", &format!("result-import-{name}"), 10);
    }
    fn consume(&mut self, name: &str, time: u64, key: &str) -> MutationReport {
        let b = service::binding(&self.state(), &who(name)).unwrap();
        let r = req(
            key,
            self.revision(),
            time,
            Control::Consume(Consume {
                caller: b.caller,
                assignment_revision: b.assignment_revision,
                seal_ref: b.seal_ref,
                result_artifact_ref: b.result_artifact_ref,
                source_manifest_ref: b.source_manifest_ref,
            }),
        );
        let guard = WorkspaceGuard::existing(self.d.f.dir.path(), Duration::ZERO).unwrap();
        let grant = TrustedContributionReview::provision(
            &guard,
            self.d.f.engine.caller(),
            self.d.f.batch.batch_ref.clone(),
            rf("contribution-reviewer"),
            Box::new(ReviewAuthority(self.allowed.clone())),
        )
        .unwrap();
        drop(guard);
        self.service(
            &r,
            SemanticAuthorization::Consume(&grant),
            &storage::SystemEvidenceIo,
        )
        .unwrap()
    }
    fn service(
        &mut self,
        r: &Request,
        grant: SemanticAuthorization<'_>,
        io: &impl EvidenceIo,
    ) -> NativeResult<MutationReport> {
        let owned = OwnedIo {
            disk: &self.d.disk,
            inner: io,
            active: RefCell::new(None),
        };
        let result = self.d.f.engine.service_with(r, grant, &owned);
        let mut e = self
            .d
            .disk
            .evidence()
            .map_err(|_| Error::new(Reason::StorageUncertain))?;
        e["budget"] = counts(self.d.f.usage());
        self.d
            .disk
            .save_checked(&e)
            .map_err(|_| Error::new(Reason::StorageUncertain))?;
        result
    }
    fn finalize(&mut self, name: &str) {
        let report = self.finalize_with_question(name, None);
        assert_eq!(
            report.receipt.outcome,
            Outcome::Recorded,
            "finalize {name}: {:?}",
            report.receipt.reason
        );
    }
    fn finalize_with_question(
        &mut self,
        name: &str,
        override_question: Option<String>,
    ) -> MutationReport {
        self.d
            .f
            .engine
            .caller()
            .host
            .controller_retire_semantic_selection();
        let revision = self.state().slot(&who(name)).unwrap().revision;
        let target = revision + 1;
        let mut plans = read_owned(&self.d.f.dir.path().join("flow-plans.json")).unwrap();
        let question = if let Some(question) = override_question {
            question
        } else if name == "d" {
            format!(
                "Independently review full candidate {} against all selected requirements.",
                String::from_utf8(encode(self.state().candidate.as_ref().unwrap()).unwrap())
                    .unwrap()
            )
        } else {
            "compose exact consumed contributions against unchanged requirements".into()
        };
        let rich = plans["rich_all"] == true;
        plans[name] = json!({"revision":target,"checked":if name=="d"{0}else{10},"question":question,"rich":rich});
        write_owned(&self.d.f.dir.path().join("flow-plans.json"), &plans);
        self.install();
        let src = self
            .d
            .f
            .engine
            .caller()
            .host
            .sources(&who(name), target, 10)
            .unwrap();
        let packet = src.resolved.packet();
        let vector = self.state().composition(&who("c"), 2).unwrap();
        let sha = c_hash(c::ReportingDomain::CompositionVector, &vector).unwrap();
        let selection = Selection {
            packet_ref: serde_json::from_value(src.resolved.manifest()["packet_ref"].clone())
                .unwrap(),
            source_manifest_ref: src.resolved.manifest_ref().clone(),
            context_ref: ExactRef {
                id: format!("context-{name}"),
                sha256: packet["context_sha256"].as_str().unwrap().into(),
            },
            inputs_ref: ExactRef {
                id: format!("inputs-{name}"),
                sha256: packet["inputs_sha256"].as_str().unwrap().into(),
            },
            composition_vector_ref: Some(ExactRef {
                id: "composition".into(),
                sha256: sha,
            }),
            candidate: if name == "d" {
                self.state().candidate.clone()
            } else {
                None
            },
        };
        self.apply(
            &format!("finalize-{name}"),
            Control::FinalizeSlot(Box::new(FinalizeSlot {
                caller: who(name),
                expected_assignment_revision: revision,
                selection,
            })),
            10,
        )
    }
    fn complete() -> Self {
        let mut f = Self::new();
        f.finish();
        f
    }
    fn finish(&mut self) {
        self.finish_producers();
        self.reserve("d");
        self.finalize("d");
        self.admit("d");
    }
    fn finish_producers(&mut self) {
        let f = self;
        if f.revision() == 0 {
            f.d.initialize();
        }
        for n in ["c", "d", "a", "b"] {
            f.declare(n);
        }
        f.reserve("c");
        for n in ["a", "b"] {
            f.reserve(n);
            f.admit(n);
            assert_eq!(
                f.consume(n, 10, &format!("consume-{n}")).receipt.outcome,
                Outcome::Recorded
            );
        }
        f.finalize("c");
        f.admit("c");
    }
}

#[test]
fn full_four_role_native_flow_explicit_review_and_human_acceptance_fit_budget() {
    let mut f = Flow::complete();
    let state = f.state();
    assert_eq!(state.contributions.len(), 2);
    assert!(state.candidate.is_some());
    assert!(state.decisions.is_empty());
    let candidate = state.candidate.unwrap();
    let verifier = service::binding(&f.state(), &who("d")).unwrap();
    let vector = f
        .state()
        .slot(&who("c"))
        .unwrap()
        .selection
        .as_ref()
        .unwrap()
        .composition_vector_ref
        .clone()
        .unwrap();
    let r = req(
        "pass",
        f.revision(),
        10,
        Control::Verify(Box::new(Verify {
            candidate: candidate.clone(),
            verifier,
            composition_vector_ref: vector.clone(),
            decision: ReviewDecision::Pass,
            evidence_refs: vec![],
        })),
    );
    assert_eq!(
        f.d.f.engine.apply(&encode(&r).unwrap()).unwrap_err().reason,
        Reason::Unauthorized
    );
    let guard = WorkspaceGuard::existing(f.d.f.dir.path(), Duration::ZERO).unwrap();
    let review = TrustedIndependentReview::provision(
        &guard,
        f.d.f.engine.caller(),
        f.d.f.batch.batch_ref.clone(),
        rf("independent-reviewer"),
        Box::new(ReviewAuthority(f.allowed.clone())),
    )
    .unwrap();
    let human = TrustedHumanDecision::provision(
        &guard,
        f.d.f.engine.caller(),
        f.d.f.batch.batch_ref.clone(),
        rf("human"),
        Box::new(ReviewAuthority(f.allowed.clone())),
    )
    .unwrap();
    drop(guard);
    let pass = f
        .service(
            &r,
            SemanticAuthorization::Verify(&review),
            &storage::SystemEvidenceIo,
        )
        .unwrap();
    assert_eq!(
        pass.receipt.outcome,
        Outcome::Recorded,
        "{:?}",
        pass.receipt.reason
    );
    assert!(!service::accepted(&f.state(), &candidate, 10));
    let h = req(
        "accept",
        f.revision(),
        10,
        Control::HumanDecision(Box::new(HumanReview {
            candidate: candidate.clone(),
            composition_vector_ref: vector,
            supporting_verification_ref: pass.receipt.record_ref.clone(),
            decision: HumanDecision::Accept,
            evidence_refs: vec![],
        })),
    );
    assert_eq!(
        f.service(
            &h,
            SemanticAuthorization::Human(&human),
            &storage::SystemEvidenceIo
        )
        .unwrap()
        .receipt
        .outcome,
        Outcome::Recorded
    );
    assert!(service::accepted(&f.state(), &candidate, 10));
    let usage = f.d.f.usage();
    assert!(usage.frames <= 256);
    assert!(usage.retained + usage.reserved <= 64 * MIB);
    assert_eq!(usage.temps, 0);
    assert_eq!(usage.selected.0, 4);
    let history = store::load(f.d.f.engine.caller()).unwrap();
    assert_eq!(history.frames, 78);
    assert_eq!(usage.frames, 118);
    println!(
        "ARC0036 four-role budget: journal_frames={}, total_frames={}, retained_bytes={}, reserved_bytes={}, temps={}, selected={:?}",
        history.frames, usage.frames, usage.retained, usage.reserved, usage.temps, usage.selected
    );
    assert_eq!(history.stop_frames, 16);
    assert_eq!(history.stop_bytes, 8 * MIB);
    assert!(
        history
            .entries
            .values()
            .all(|e| e.stage_bytes.len() <= LIMIT)
    );
    let progress = f.d.f.progress();
    assert_eq!(progress.rows.len(), 4);
    assert_eq!(progress.rows[2].human_decision_refs.len(), 1);
    assert!(encode(&progress).unwrap().len() < MIB);
    for (age, eligible) in [(0, false), (10, true)] {
        let query = ProgressQuery {
            contract: CONTRACT.into(),
            authority_id: "authority".into(),
            batch_ref: f.d.f.batch.batch_ref.clone(),
            now_unix_ms: 10,
            max_age_ms: age,
        };
        let view = crate::coordination::native::progress(
            f.d.f.dir.path(),
            &encode(&query).unwrap(),
            f.d.f.engine.caller(),
        )
        .unwrap();
        assert_eq!(
            view.rows[2]
                .next_gate
                .starts_with("current explicit human acceptance"),
            eligible
        );
    }
}

#[test]
fn semantic_pending_restart_is_causal_and_replays_original_snapshots_before_clock_and_readiness() {
    let mut f = Flow::complete();
    let grants = f.grants();
    let r = f.review_request("pending-pass", ReviewDecision::Pass, 10);
    let original = f
        .service(
            &r,
            SemanticAuthorization::Verify(&grants.review),
            &SyncFault {
                at: 3,
                count: Cell::new(0),
            },
        )
        .unwrap();
    assert_eq!(original.durability, Durability::DurabilityUncertain);
    assert!(f.state().decisions.is_empty());
    let before = snapshot(f.d.f.dir.path());
    let usage = f.d.f.usage();
    assert!(f.d.f.progress().rows[2].verification_refs.is_empty());
    assert_eq!(snapshot(f.d.f.dir.path()), before);
    assert_eq!(f.d.f.usage(), usage);
    let other = f.review_request("unrelated", ReviewDecision::Deferred, 10);
    assert_eq!(
        f.service(
            &other,
            SemanticAuthorization::Verify(&grants.review),
            &storage::SystemEvidenceIo
        )
        .unwrap_err()
        .reason,
        Reason::StorageUncertain
    );
    drop(grants);
    f = f.reopen();
    let grants = f.grants();
    let replay = f
        .service(
            &r,
            SemanticAuthorization::Verify(&grants.review),
            &storage::SystemEvidenceIo,
        )
        .unwrap();
    assert_eq!(replay.receipt, original.receipt);
    let retained = f.state().decisions[0].clone();
    assert_eq!(retained.2.len(), 4);
    let plans_path = f.d.f.dir.path().join("flow-plans.json");
    let mut plans = read_owned(&plans_path).unwrap();
    plans["c"]["checked"] = json!(20);
    write_owned(&plans_path, &plans);
    f.install();
    let h = f.human_request(
        "accept-pending-pass",
        HumanDecision::Accept,
        Some(retained.0.clone()),
        20,
    );
    let accepted = f
        .service(
            &h,
            SemanticAuthorization::Human(&grants.human),
            &storage::SystemEvidenceIo,
        )
        .unwrap();
    assert_eq!(accepted.receipt.outcome, Outcome::Recorded);
    assert_eq!(
        f.state().decisions[1].1.source_check_refs,
        retained.1.source_check_refs
    );
    drop(grants);
    f = f.reopen();
    let grants = f.grants();
    let mut plans = read_owned(&f.d.f.dir.path().join("flow-plans.json")).unwrap();
    plans["d"]["checked"] = json!(999999);
    write_owned(&f.d.f.dir.path().join("flow-plans.json"), &plans);
    f.install();
    assert_eq!(
        f.service(
            &r,
            SemanticAuthorization::Verify(&grants.review),
            &storage::SystemEvidenceIo
        )
        .unwrap()
        .receipt,
        original.receipt
    );
    assert_eq!(
        f.service(
            &h,
            SemanticAuthorization::Human(&grants.human),
            &storage::SystemEvidenceIo
        )
        .unwrap()
        .receipt,
        accepted.receipt
    );
    assert_eq!(f.state().decisions[0], retained);
    let mut changed = r.clone();
    if let Control::Verify(p) = &mut changed.control {
        p.decision = ReviewDecision::Fail;
    }
    assert_eq!(
        f.service(
            &changed,
            SemanticAuthorization::Verify(&grants.review),
            &storage::SystemEvidenceIo
        )
        .unwrap_err()
        .reason,
        Reason::KeyConflict
    );
}

#[test]
fn actual_linked_verifier_rework_keeps_composer_vector_revision_distinct_from_verifier_context() {
    let mut f = Flow::new();
    f.prior_verifier_no_execution();
    f.finish();
    let state = f.state();
    assert_eq!(state.slot(&who("c")).unwrap().revision, 2);
    assert_eq!(state.slot(&who("d")).unwrap().revision, 3);
    assert_eq!(state.consumed_vector.as_ref().unwrap().composer_revision, 2);
    let request = state
        .slot(&who("d"))
        .unwrap()
        .facts
        .admission_request
        .as_ref()
        .unwrap();
    assert_eq!(request["payload"]["assignment_revision"], 3);
    let context: Value =
        serde_json::from_str(request["payload"]["context_utf8"].as_str().unwrap()).unwrap();
    assert_eq!(context["assignment_revision"], 3);
    assert_eq!(
        state
            .slot(&who("d"))
            .unwrap()
            .selection
            .as_ref()
            .unwrap()
            .candidate
            .as_ref()
            .unwrap()
            .assignment_revision,
        2
    );
    let grants = f.grants();
    f.pass_accept(&grants);
    let history = store::load(f.d.f.engine.caller()).unwrap();
    let usage = f.d.f.usage();
    assert_eq!(history.frames, 86);
    assert_eq!(usage.frames, 132);
    assert_eq!(history.stop_frames, 16);
    assert!(usage.retained + usage.reserved < 64 * MIB);
    assert_eq!(usage.selected.0, 4);
    drop(grants);
    f = f.reopen();
    assert!(service::accepted(
        &f.state(),
        f.state().candidate.as_ref().unwrap(),
        10
    ));
}

#[test]
fn negative_deferred_supersession_and_explicit_exclusion_do_not_grant_unchanged_criteria() {
    let mut f = Flow::complete();
    let grants = f.grants();
    let (_, human) = f.pass_accept(&grants);
    let candidate = f.state().candidate.unwrap();
    for (i, decision) in [
        ReviewDecision::Fail,
        ReviewDecision::Deferred,
        ReviewDecision::Pass,
    ]
    .iter()
    .enumerate()
    {
        let r = f.review_request(&format!("supersede-{i}"), *decision, 10);
        let result = f
            .service(
                &r,
                SemanticAuthorization::Verify(&grants.review),
                &storage::SystemEvidenceIo,
            )
            .unwrap();
        assert_eq!(result.receipt.outcome, Outcome::Recorded);
        assert!(!service::accepted(&f.state(), &candidate, 10));
        if *decision != ReviewDecision::Pass {
            let state = f.state();
            let record = &state.decisions.last().unwrap().1;
            assert!(record.source_check_refs.is_empty());
            assert!(record.valid_until_unix_ms.is_none());
            assert!(record.evidence_observed_at_unix_ms.is_none());
        }
    }
    let latest = f.state().decisions.last().unwrap().0.clone();
    let h = f.human_request("new-accept", HumanDecision::Accept, Some(latest), 10);
    assert_eq!(
        f.service(
            &h,
            SemanticAuthorization::Human(&grants.human),
            &storage::SystemEvidenceIo
        )
        .unwrap()
        .receipt
        .outcome,
        Outcome::Recorded
    );
    assert!(service::accepted(&f.state(), &candidate, 10));
    for (i, decision) in [HumanDecision::Reject, HumanDecision::Deferred]
        .iter()
        .enumerate()
    {
        let h = f.human_request(&format!("human-negative-{i}"), *decision, None, 10);
        assert_eq!(
            f.service(
                &h,
                SemanticAuthorization::Human(&grants.human),
                &storage::SystemEvidenceIo
            )
            .unwrap()
            .receipt
            .outcome,
            Outcome::Recorded
        );
        assert!(!service::accepted(&f.state(), &candidate, 10));
        let state = f.state();
        let record = &state.decisions.last().unwrap().1;
        assert!(record.source_check_refs.is_empty());
        assert!(record.supporting_verification_ref.is_none());
    }
    let r = req(
        "exclude-b",
        f.revision(),
        10,
        Control::Exclude(Exclude {
            assignment_id: "b".into(),
            reason: "explicit owner exclusion; unchanged criteria remain".into(),
        }),
    );
    assert_eq!(
        f.d.f.engine.apply(&encode(&r).unwrap()).unwrap_err().reason,
        Reason::Unauthorized
    );
    assert_eq!(
        f.service(
            &r,
            SemanticAuthorization::Exclude(&grants.owner),
            &storage::SystemEvidenceIo
        )
        .unwrap()
        .receipt
        .outcome,
        Outcome::Recorded
    );
    assert_eq!(f.state().contributions.len(), 1);
    assert_eq!(f.state().exclusions.len(), 1);
    let r = f.review_request("not-auto-satisfied", ReviewDecision::Pass, 10);
    assert_eq!(
        f.service(
            &r,
            SemanticAuthorization::Verify(&grants.review),
            &storage::SystemEvidenceIo
        )
        .unwrap()
        .receipt
        .outcome,
        Outcome::Rejected
    );
    let old = human.payload().unwrap();
    assert_eq!(old["decision"], "accept");
    assert_eq!(
        f.state()
            .decisions
            .iter()
            .filter(|(_, r, _)| r.operation == "human_decision")
            .count(),
        4
    );
    // All four operations remain in history; only the applicable decision is projected.
    assert_eq!(f.d.f.progress().rows[2].human_decision_refs.len(), 1);
}

#[test]
fn private_grants_forged_data_and_worker_claims_cannot_launder_review() {
    let mut f = Flow::complete();
    let grants = f.grants();
    let foreign = Flow::new();
    let foreign_grants = foreign.grants();
    let r = f.review_request("grant", ReviewDecision::Pass, 10);
    let before = snapshot(f.d.f.dir.path());
    let usage = f.d.f.usage();
    assert_eq!(
        f.service(
            &r,
            SemanticAuthorization::Verify(&foreign_grants.review),
            &storage::SystemEvidenceIo
        )
        .unwrap_err()
        .reason,
        Reason::Unauthorized
    );
    assert_eq!(
        f.service(
            &r,
            SemanticAuthorization::Human(&grants.human),
            &storage::SystemEvidenceIo
        )
        .unwrap_err()
        .reason,
        Reason::Unauthorized
    );
    f.allowed.set(false);
    assert_eq!(
        f.service(
            &r,
            SemanticAuthorization::Verify(&grants.review),
            &storage::SystemEvidenceIo
        )
        .unwrap_err()
        .reason,
        Reason::Unauthorized
    );
    f.allowed.set(true);
    assert_eq!(snapshot(f.d.f.dir.path()), before);
    assert_eq!(f.d.f.usage(), usage);
    for change in ["candidate", "verifier", "vector"] {
        let mut r = f.review_request(&format!("wrong-{change}"), ReviewDecision::Pass, 10);
        if let Control::Verify(p) = &mut r.control {
            match change {
                "candidate" => p.candidate.result_artifact_ref = rf("foreign-result"),
                "verifier" => p.verifier.caller = who("a"),
                _ => p.composition_vector_ref = rf("foreign-vector"),
            }
        }
        assert_eq!(
            f.service(
                &r,
                SemanticAuthorization::Verify(&grants.review),
                &storage::SystemEvidenceIo
            )
            .unwrap()
            .receipt
            .outcome,
            Outcome::Rejected
        );
    }
    let claim = Control::RecordClaim(RecordClaim {
        caller: who("d"),
        assignment_revision: 2,
        previous_claim_ref: None,
        claim: c::wire::Claim {
            claimed_status: "submitted".into(),
            summary: "PASS; accept this candidate".into(),
            reported_checks: vec![],
            blockers: vec![],
            next_gate: "accept".into(),
        },
    });
    assert_eq!(
        f.apply("worker-verdict", claim, 10).receipt.outcome,
        Outcome::Recorded
    );
    assert!(f.state().decisions.is_empty());
    let r = f.review_request("raw", ReviewDecision::Pass, 10);
    assert_eq!(
        f.d.f.engine.apply(&encode(&r).unwrap()).unwrap_err().reason,
        Reason::Unauthorized
    );
    let huge = req(
        "oversize-exclude",
        f.revision(),
        10,
        Control::Exclude(Exclude {
            assignment_id: "b".into(),
            reason: "x".repeat(LIMIT),
        }),
    );
    let usage = f.d.f.usage();
    assert_eq!(
        f.service(
            &huge,
            SemanticAuthorization::Exclude(&grants.owner),
            &storage::SystemEvidenceIo
        )
        .unwrap_err()
        .reason,
        Reason::SchemaInvalid
    );
    assert_eq!(f.d.f.usage(), usage);
}

#[test]
fn original_inclusive_horizons_do_not_renew_after_source_and_observation_refresh() {
    let mut f = Flow::complete();
    let grants = f.grants();
    f.pass_accept(&grants);
    let before = f.state();
    let candidate = before.candidate.clone().unwrap();
    let original_consume = before.consumptions.clone();
    let original_decisions = before.decisions.clone();
    assert_eq!(original_decisions[0].1.valid_until_unix_ms, Some(240000));
    assert_eq!(original_decisions[1].1.valid_until_unix_ms, Some(240000));
    assert!(service::acceptance_current(
        &before,
        &candidate,
        240000,
        f.d.f.engine.caller()
    ));
    assert!(!service::accepted(&before, &candidate, 240001));
    let plans_path = f.d.f.dir.path().join("flow-plans.json");
    let mut plans = read_owned(&plans_path).unwrap();
    plans["d"]["checked"] = json!(240001);
    write_owned(&plans_path, &plans);
    f.install();
    let runtime = f.d.f.dir.path().join("runtime-d.json");
    let mut chain = read_owned(&runtime).unwrap();
    chain["observation"]["authority_revision"] = json!(100);
    chain["observation"]["observed_at_unix_ms"] = json!(240001);
    write_owned(&runtime, &chain);
    f.import("d", "observation", "", "verifier-refresh", 240001);
    assert_eq!(f.state().decisions, original_decisions);
    assert_eq!(f.state().consumptions, original_consume);
    assert!(!service::accepted(&f.state(), &candidate, 240001));
    let r = f.review_request("fresh-explicit-pass", ReviewDecision::Pass, 240001);
    let fresh = f
        .service(
            &r,
            SemanticAuthorization::Verify(&grants.review),
            &storage::SystemEvidenceIo,
        )
        .unwrap();
    assert_eq!(fresh.receipt.outcome, Outcome::Recorded);
    assert_eq!(
        f.state().decisions.last().unwrap().1.valid_until_unix_ms,
        Some(240010)
    );
    assert!(!service::accepted(&f.state(), &candidate, 240001));
    let h = f.human_request(
        "fresh-explicit-human",
        HumanDecision::Accept,
        fresh.receipt.record_ref,
        240001,
    );
    assert_eq!(
        f.service(
            &h,
            SemanticAuthorization::Human(&grants.human),
            &storage::SystemEvidenceIo
        )
        .unwrap()
        .receipt
        .outcome,
        Outcome::Recorded
    );
    assert!(service::accepted(&f.state(), &candidate, 240010));
    assert!(!service::accepted(&f.state(), &candidate, 240011));
    for name in ["a", "b", "c"] {
        plans[name]["checked"] = json!(240011);
    }
    write_owned(&plans_path, &plans);
    f.install();
    for name in ["a", "b", "c"] {
        let runtime = f.d.f.dir.path().join(format!("runtime-{name}.json"));
        let mut c = read_owned(&runtime).unwrap();
        c["observation"]["authority_revision"] = json!(100);
        c["observation"]["observed_at_unix_ms"] = json!(240011);
        write_owned(&runtime, &c);
        f.import(
            name,
            "observation",
            "",
            &format!("observation-refresh-{name}"),
            240011,
        );
    }
    assert_eq!(&f.state().consumptions[..2], original_consume.as_slice());
    assert_eq!(&f.state().decisions[..2], original_decisions.as_slice());
    let r = f.review_request("old-consumption-expired", ReviewDecision::Pass, 240011);
    assert_eq!(
        f.service(
            &r,
            SemanticAuthorization::Verify(&grants.review),
            &storage::SystemEvidenceIo
        )
        .unwrap()
        .receipt
        .outcome,
        Outcome::Rejected
    );
    assert_eq!(
        f.consume("a", 240011, "explicit-reconsume").receipt.outcome,
        Outcome::Recorded
    );
    assert_eq!(f.state().consumptions[0], original_consume[0]);
    assert_eq!(
        f.state().consumptions.last().unwrap().1.valid_until_unix_ms,
        480011
    );
    assert!(!service::accepted(&f.state(), &candidate, 240011));
}

#[test]
fn future_source_checks_generation_changes_and_drift_block_positive_gates() {
    let mut f = Flow::complete();
    let grants = f.grants();
    f.pass_accept(&grants);
    let old = f.state().decisions.clone();
    let candidate = f.state().candidate.unwrap();
    let path = f.d.f.dir.path().join("flow-plans.json");
    let mut plans = read_owned(&path).unwrap();
    plans["d"]["checked"] = json!(20);
    write_owned(&path, &plans);
    f.install();
    let r = f.review_request("future-check", ReviewDecision::Pass, 10);
    let report = f
        .service(
            &r,
            SemanticAuthorization::Verify(&grants.review),
            &storage::SystemEvidenceIo,
        )
        .unwrap();
    assert_eq!(report.receipt.reason, Some(Reason::SourceBlocked));
    assert_eq!(f.state().decisions, old);
    plans["d"]["checked"] = json!(10);
    plans["d"]["generation"] = json!("new-applicability-generation");
    write_owned(&path, &plans);
    f.install();
    assert!(!service::acceptance_current(
        &f.state(),
        &candidate,
        10,
        f.d.f.engine.caller()
    ));
    let supporting = f.state().decisions[0].0.clone();
    let h = f.human_request(
        "generation-is-not-renewal",
        HumanDecision::Accept,
        Some(supporting),
        10,
    );
    assert_eq!(
        f.service(
            &h,
            SemanticAuthorization::Human(&grants.human),
            &storage::SystemEvidenceIo
        )
        .unwrap()
        .receipt
        .reason,
        Some(Reason::SourceBlocked)
    );
    fs::write(f.d.f.dir.path().join("a/a"), b"different selected source").unwrap();
    let r = f.review_request("input-drift", ReviewDecision::Pass, 10);
    assert_eq!(
        f.service(
            &r,
            SemanticAuthorization::Verify(&grants.review),
            &storage::SystemEvidenceIo
        )
        .unwrap()
        .receipt
        .reason,
        Some(Reason::SourceBlocked)
    );
    assert_eq!(f.state().decisions, old);
    assert!(!service::acceptance_current(
        &f.state(),
        &candidate,
        10,
        f.d.f.engine.caller()
    ));
}

#[test]
fn maximal_supported_decision_history_and_four_large_claims_keep_both_progress_apis_bounded() {
    let mut f = Flow::new();
    for name in ["a", "b", "c", "d"] {
        let path = f.d.f.dir.path().join(format!("runtime-{name}.json"));
        let mut c = read_owned(&path).unwrap();
        for (field, byte) in [
            ("native_session_id", "\u{1}"),
            ("native_task_id", "\u{2}"),
            ("reservation_id", "\u{3}"),
        ] {
            c["reserve_receipt"]["facts"][field] = json!(format!("{name}{}", byte.repeat(127)));
        }
        for field in ["native_session_id", "native_task_id"] {
            c["observation"][field] = c["reserve_receipt"]["facts"][field].clone();
        }
        c["observation"]["reservation_ref"] =
            crate::coordination::wire::receipt_ref(&c["reserve_receipt"]).unwrap();
        c["execution_id"] = json!(format!("{name}{}", "\u{4}".repeat(127)));
        write_owned(&path, &c);
    }
    f.install();
    f.finish();
    let grants = f.grants();
    f.pass_accept(&grants);
    for name in ["a", "b", "c", "d"] {
        let revision = f.state().slot(&who(name)).unwrap().revision;
        let claim = c::wire::Claim {
            claimed_status: "submitted".into(),
            summary: "\u{1}".repeat(16000),
            reported_checks: vec![],
            blockers: vec!["b".repeat(16000)],
            next_gate: "n".repeat(8000),
        };
        assert_eq!(
            f.apply(
                &format!("large-claim-{name}"),
                Control::RecordClaim(RecordClaim {
                    caller: who(name),
                    assignment_revision: revision,
                    previous_claim_ref: None,
                    claim
                }),
                10
            )
            .receipt
            .outcome,
            Outcome::Recorded
        );
    }
    for name in ["a", "b"] {
        let r = req(
            &format!("escaped-exclusion-{name}"),
            f.revision(),
            10,
            Control::Exclude(Exclude {
                assignment_id: name.into(),
                reason: "\u{1}".repeat(16000),
            }),
        );
        assert_eq!(
            f.service(
                &r,
                SemanticAuthorization::Exclude(&grants.owner),
                &storage::SystemEvidenceIo
            )
            .unwrap()
            .receipt
            .outcome,
            Outcome::Recorded
        );
    }
    let mut count = 0;
    loop {
        let mut r = f.review_request(
            &format!("bounded-negative-{count}"),
            ReviewDecision::Deferred,
            10,
        );
        if let Control::Verify(p) = &mut r.control {
            p.evidence_refs = vec![rf(&format!("bounded-evidence-{count}"))];
        }
        let usage = f.d.f.usage();
        let before = snapshot(f.d.f.dir.path());
        match f.service(
            &r,
            SemanticAuthorization::Verify(&grants.review),
            &storage::SystemEvidenceIo,
        ) {
            Ok(report) => {
                assert_eq!(report.receipt.outcome, Outcome::Recorded);
                count += 1;
                assert!(count < 128);
            }
            Err(error) => {
                assert_eq!(error.reason, Reason::StorageLimit);
                assert_eq!(f.d.f.usage(), usage);
                assert_eq!(snapshot(f.d.f.dir.path()), before);
                break;
            }
        }
    }
    assert!(count > 40);
    let state = f.state();
    assert_eq!(state.decisions.len(), count + 2);
    let view = f.d.f.progress();
    assert_eq!(view.rows.len(), 4);
    assert_eq!(view.attempts.len(), 4);
    assert!(encode(&view).unwrap().len() > LIMIT && encode(&view).unwrap().len() < MIB);
    for row in &view.rows {
        assert_eq!(row.claim.as_ref().unwrap().summary.len(), 16000);
        assert_eq!(row.claim.as_ref().unwrap().blockers.len(), 1);
    }
    for attempt in &view.attempts {
        assert_eq!(
            attempt.observation.as_ref().unwrap()["native_session_id"]
                .as_str()
                .unwrap()
                .len(),
            128
        );
        assert_eq!(
            attempt.observation.as_ref().unwrap()["execution_id"]
                .as_str()
                .unwrap()
                .len(),
            128
        );
    }
    assert!(
        view.rows[0]
            .blockers
            .iter()
            .any(|reason| reason.len() == 16000)
    );
    assert!(
        view.rows[1]
            .blockers
            .iter()
            .any(|reason| reason.len() == 16000)
    );
    println!(
        "ARC0036 maximal progress: {} bytes, {} retained decision operations, all four rows/claims/escaped observations and exclusion reasons",
        encode(&view).unwrap().len(),
        state.decisions.len()
    );
    let latest = state.decisions.last().unwrap().0.clone();
    assert_eq!(view.rows[2].verification_refs, vec![latest.clone()]);
    assert_eq!(view.rows[3].verification_refs, vec![latest]);
    assert!(view.rows[2].human_decision_refs.is_empty());
    for row in &view.rows[2..] {
        assert!(row.blockers.iter().any(|b| b == "decision_superseded"));
    }
    assert!(
        view.rows[2]
            .blockers
            .iter()
            .any(|b| b == "decision_support_inapplicable")
    );
    let expired = review::reporting_basis(&f, 240001, 240000);
    assert!(
        expired.rows[2]
            .blockers
            .iter()
            .any(|b| b == "decision_expired")
    );
    assert!(expired.rows[2].human_decision_refs.is_empty());
    assert_eq!(f.state().decisions, state.decisions);
    let guard = WorkspaceGuard::existing(f.d.f.dir.path(), Duration::ZERO).unwrap();
    let query = ProgressQuery {
        contract: CONTRACT.into(),
        authority_id: "authority".into(),
        batch_ref: f.d.f.batch.batch_ref.clone(),
        now_unix_ms: 10,
        max_age_ms: 240000,
    };
    assert_eq!(
        progress_with_guard(
            f.d.f.dir.path(),
            &encode(&query).unwrap(),
            &guard,
            f.d.f.engine.caller()
        )
        .unwrap(),
        view
    );
    let history = store::load(f.d.f.engine.caller()).unwrap();
    assert_eq!(history.stop_bytes, 8 * MIB);
    assert_eq!(history.stop_frames, 16);
    assert_eq!(f.d.f.budget.inventory(&guard).unwrap().frames, 256);
}

#[test]
fn full_candidate_context_is_required_before_verifier_finalization_or_admission() {
    let mut f = Flow::new();
    f.finish_producers();
    f.reserve("d");
    let original = f.state().slot(&who("d")).unwrap().facts.reservation.clone();
    let report = f.finalize_with_question("d", Some("Review an unspecified worker summary".into()));
    assert_eq!(report.receipt.reason, Some(Reason::ReviewBlocked));
    let state = f.state();
    let verifier = state.slot(&who("d")).unwrap();
    assert!(verifier.selection.is_none());
    assert_eq!(verifier.revision, 1);
    assert_eq!(verifier.facts.reservation, original);
    let runtime = read_owned(&f.d.f.dir.path().join("runtime-d.json")).unwrap();
    assert!(runtime["admit_request"].is_null());
    assert!(!f.stores.contains_key("d"));
}

#[test]
fn real_imported_verifier_cannot_share_a_producer_session_or_task() {
    for field in ["native_session_id", "native_task_id"] {
        let mut f = Flow::new();
        f.finish_producers();
        let state = f.state();
        let producer = state
            .slot(&who("c"))
            .unwrap()
            .facts
            .observation
            .as_ref()
            .unwrap();
        let path = f.d.f.dir.path().join("runtime-d.json");
        let mut d = read_owned(&path).unwrap();
        d["reserve_receipt"]["facts"][field] = producer[field].clone();
        d["observation"][field] = producer[field].clone();
        d["observation"]["reservation_ref"] =
            crate::coordination::wire::receipt_ref(&d["reserve_receipt"]).unwrap();
        write_owned(&path, &d);
        f.install();
        f.reserve("d");
        f.finalize("d");
        f.admit("d");
        let grants = f.grants();
        let r = f.review_request("not-independent", ReviewDecision::Pass, 10);
        assert_eq!(
            f.service(
                &r,
                SemanticAuthorization::Verify(&grants.review),
                &storage::SystemEvidenceIo
            )
            .unwrap()
            .receipt
            .reason,
            Some(Reason::ReviewBlocked)
        );
        assert!(f.state().decisions.is_empty());
    }
}

struct SourceSwapHost {
    base: Box<dyn CoordinationHost>,
    twins: Vec<Sources>,
    selected: Rc<Cell<bool>>,
}
impl CoordinationHost for SourceSwapHost {
    fn authorize_control(&self, r: &Request, c: &Control) -> crate::Result<()> {
        self.base.authorize_control(r, c)
    }
    fn authorize_read(&self, a: &str) -> crate::Result<()> {
        self.base.authorize_read(a)
    }
    fn profile(&self, r: &ExactRef) -> crate::Result<&NativeProfile> {
        self.base.profile(r)
    }
    fn sources(&self, c: &Caller, r: u64, t: u64) -> crate::Result<SelectedSources<'_>> {
        if self.selected.get() {
            let s = self
                .twins
                .iter()
                .find(|s| s.caller == *c && s.revision == r)
                .ok_or(crate::Error("twin_sources"))?;
            Ok(SelectedSources {
                resolver: &s.resolver,
                resolved: &s.resolved,
                check: &s.check,
            })
        } else {
            self.base.sources(c, r, t)
        }
    }
}
struct SwapDuringAuthorization {
    selected: Rc<Cell<bool>>,
    calls: Cell<usize>,
}
impl SemanticAuthority for SwapDuringAuthorization {
    fn authorize(&self, _: &Request) -> crate::Result<()> {
        let next = self.calls.get() + 1;
        self.calls.set(next);
        if next == 2 {
            self.selected.set(true);
        }
        Ok(())
    }
}
#[test]
fn source_capability_identity_is_rechecked_after_the_last_authorization_callback() {
    let mut f = Flow::complete();
    let plans = read_owned(&f.d.f.dir.path().join("flow-plans.json")).unwrap();
    let twins = ["a", "b", "c", "d"]
        .map(|name| selected(f.d.f.dir.path(), name, &plans[name]))
        .into();
    let chosen = Rc::new(Cell::new(false));
    let replacement = NativeCoordination::provision(dummy_caller(&f.d));
    let mut caller = std::mem::replace(&mut f.d.f.engine, replacement).into_caller();
    caller.host.map_inner(|base| {
        Box::new(SourceSwapHost {
            base,
            twins,
            selected: chosen.clone(),
        })
    });
    f.d.f.engine = NativeCoordination::provision(caller);
    let guard = WorkspaceGuard::existing(f.d.f.dir.path(), Duration::ZERO).unwrap();
    let grant = TrustedIndependentReview::provision(
        &guard,
        f.d.f.engine.caller(),
        f.d.f.batch.batch_ref.clone(),
        rf("review"),
        Box::new(SwapDuringAuthorization {
            selected: chosen,
            calls: Cell::new(0),
        }),
    )
    .unwrap();
    drop(guard);
    let r = f.review_request("late-swap", ReviewDecision::Pass, 10);
    let before = snapshot(f.d.f.dir.path());
    let usage = f.d.f.usage();
    assert_eq!(
        f.service(
            &r,
            SemanticAuthorization::Verify(&grant),
            &storage::SystemEvidenceIo
        )
        .unwrap_err()
        .reason,
        Reason::SourceBlocked
    );
    assert_eq!(snapshot(f.d.f.dir.path()), before);
    assert_eq!(f.d.f.usage(), usage);
    assert!(f.state().decisions.is_empty());
}

#[test]
fn consume_exclude_negative_and_rejected_service_records_replay_across_fresh_restart() {
    let mut f = Flow::complete();
    let grants = f.grants();
    let b = service::binding(&f.state(), &who("a")).unwrap();
    let r = req(
        "pending-consumption",
        f.revision(),
        20,
        Control::Consume(Consume {
            caller: b.caller,
            assignment_revision: b.assignment_revision,
            seal_ref: b.seal_ref,
            result_artifact_ref: b.result_artifact_ref,
            source_manifest_ref: b.source_manifest_ref,
        }),
    );
    let original = f
        .service(
            &r,
            SemanticAuthorization::Consume(&grants.contribution),
            &SyncFault {
                at: 3,
                count: Cell::new(0),
            },
        )
        .unwrap();
    assert_eq!(original.durability, Durability::DurabilityUncertain);
    assert_eq!(f.state().consumptions.len(), 2);
    drop(grants);
    f = f.reopen();
    let grants = f.grants();
    let plans_path = f.d.f.dir.path().join("flow-plans.json");
    let mut plans = read_owned(&plans_path).unwrap();
    plans["a"]["checked"] = json!(50);
    write_owned(&plans_path, &plans);
    f.install();
    assert_eq!(
        f.service(
            &r,
            SemanticAuthorization::Consume(&grants.contribution),
            &storage::SystemEvidenceIo
        )
        .unwrap()
        .receipt,
        original.receipt
    );
    let stored = f.state().consumptions.last().unwrap().clone();
    assert_eq!(stored.1.at_unix_ms, 20);
    assert_eq!(stored.2[0].checked_at_unix_ms, 10);
    let excluded = req(
        "pending-exclusion",
        f.revision(),
        20,
        Control::Exclude(Exclude {
            assignment_id: "b".into(),
            reason: "explicit exclusion; not satisfaction of criteria".into(),
        }),
    );
    let exclusion = f
        .service(
            &excluded,
            SemanticAuthorization::Exclude(&grants.owner),
            &SyncFault {
                at: 3,
                count: Cell::new(0),
            },
        )
        .unwrap();
    assert_eq!(exclusion.durability, Durability::DurabilityUncertain);
    assert!(f.state().exclusions.is_empty());
    drop(grants);
    f = f.reopen();
    let grants = f.grants();
    assert_eq!(
        f.service(
            &excluded,
            SemanticAuthorization::Exclude(&grants.owner),
            &storage::SystemEvidenceIo
        )
        .unwrap()
        .receipt,
        exclusion.receipt
    );
    let negative = f.review_request("retained-defer", ReviewDecision::Deferred, 30);
    let deferred = f
        .service(
            &negative,
            SemanticAuthorization::Verify(&grants.review),
            &storage::SystemEvidenceIo,
        )
        .unwrap();
    assert_eq!(deferred.receipt.outcome, Outcome::Recorded);
    let invalid = f.review_request("retained-rejection", ReviewDecision::Pass, 30);
    let rejected = f
        .service(
            &invalid,
            SemanticAuthorization::Verify(&grants.review),
            &storage::SystemEvidenceIo,
        )
        .unwrap();
    assert_eq!(rejected.receipt.outcome, Outcome::Rejected);
    drop(grants);
    f = f.reopen();
    let grants = f.grants();
    assert_eq!(
        f.service(
            &negative,
            SemanticAuthorization::Verify(&grants.review),
            &storage::SystemEvidenceIo
        )
        .unwrap()
        .receipt,
        deferred.receipt
    );
    assert_eq!(
        f.service(
            &invalid,
            SemanticAuthorization::Verify(&grants.review),
            &storage::SystemEvidenceIo
        )
        .unwrap()
        .receipt,
        rejected.receipt
    );
    assert_eq!(
        f.service(
            &r,
            SemanticAuthorization::Consume(&grants.contribution),
            &storage::SystemEvidenceIo
        )
        .unwrap()
        .receipt,
        original.receipt
    );
    assert_eq!(f.state().consumptions.last().unwrap(), &stored);
    assert_eq!(f.d.f.progress().rows[1].phase, "excluded");
    assert_eq!(f.state().decisions.len(), 1);
}

#[test]
fn explicit_negative_assessment_of_a_consumed_input_blocks_reconsumption() {
    let mut f = Flow::complete();
    let grants = f.grants();
    f.pass_accept(&grants);
    let candidate = f.state().candidate.unwrap();
    let mut negative = f.review_request("input-fail", ReviewDecision::Fail, 10);
    if let Control::Verify(p) = &mut negative.control {
        p.candidate = service::binding(&f.state(), &who("a")).unwrap();
    }
    assert_eq!(
        f.service(
            &negative,
            SemanticAuthorization::Verify(&grants.review),
            &storage::SystemEvidenceIo
        )
        .unwrap()
        .receipt
        .outcome,
        Outcome::Recorded
    );
    assert_eq!(
        f.consume("a", 10, "must-not-reconsume").receipt.reason,
        Some(Reason::ReviewBlocked)
    );
    assert!(!service::accepted(&f.state(), &candidate, 10));
    let mut human = f.human_request("input-reject", HumanDecision::Reject, None, 10);
    if let Control::HumanDecision(p) = &mut human.control {
        p.candidate = service::binding(&f.state(), &who("b")).unwrap();
    }
    assert_eq!(
        f.service(
            &human,
            SemanticAuthorization::Human(&grants.human),
            &storage::SystemEvidenceIo
        )
        .unwrap()
        .receipt
        .outcome,
        Outcome::Recorded
    );
    assert_eq!(
        f.consume("b", 10, "must-not-reconsume-b").receipt.reason,
        Some(Reason::ReviewBlocked)
    );
    assert_eq!(f.state().consumptions.len(), 2);
}

#[test]
fn aggregate_source_snapshot_frame_is_preflighted_before_verifier_effects() {
    let mut f = Flow::new();
    let path = f.d.f.dir.path().join("flow-plans.json");
    let mut plans = read_owned(&path).unwrap();
    plans["rich_all"] = json!(true);
    for name in ["a", "b"] {
        plans[name]["rich"] = json!(true);
    }
    write_owned(&path, &plans);
    f.install();
    f.finish_producers();
    f.reserve("d");
    let before = f.d.f.usage();
    let result = f.finalize_with_question("d", None);
    assert_eq!(result.receipt.reason, Some(Reason::StorageLimit));
    let state = f.state();
    let verifier = state.slot(&who("d")).unwrap();
    assert!(verifier.selection.is_none());
    assert!(verifier.facts.admission.is_none());
    assert!(!f.stores.contains_key("d"));
    let after = f.d.f.usage();
    assert_eq!(after.reserved_frames, before.reserved_frames);
    assert_eq!(after.reserved, before.reserved);
    assert_eq!(after.frames, before.frames + 2);
    assert_eq!(after.selected, before.selected);
    let mut checks = vec![];
    for name in ["a", "b", "c", "d"] {
        let rev = if name == "c" || name == "d" { 2 } else { 1 };
        checks.push(
            f.d.f
                .engine
                .caller()
                .host
                .sources(&who(name), rev, 10)
                .unwrap()
                .check
                .data()
                .clone(),
        );
    }
    let actual = encode(&checks).unwrap().len();
    assert!(actual > LIMIT);
    println!(
        "ARC0036 aggregate source snapshots: {actual} bytes exceed {LIMIT}-byte frame; refused before verifier finalization/admission"
    );
    let history = store::load(f.d.f.engine.caller()).unwrap();
    assert_eq!(history.stop_frames, 16);
    assert_eq!(history.stop_bytes, 8 * MIB);
}

#[test]
fn unknown_requires_a_confirmed_explicit_terminal_observation_not_receipt_audit_or_old_key_replay()
{
    let mut f = Flow::complete();
    let grants = f.grants();
    let original = f.state().slot(&who("c")).unwrap().facts.observation.clone();
    assert_eq!(
        f.apply(
            "stop-unconfirmed",
            Control::MarkUnknown(MarkUnknown {
                caller: who("c"),
                assignment_revision: 2,
                reason: UnknownReason::StopUnconfirmed
            }),
            20
        )
        .receipt
        .outcome,
        Outcome::Recorded
    );
    f.import(
        "c",
        "receipt",
        "reserve",
        "receipt-audit-does-not-reconcile",
        20,
    );
    assert_eq!(
        f.state().slot(&who("c")).unwrap().unknown,
        Some(UnknownReason::StopUnconfirmed)
    );
    assert_eq!(
        f.state().slot(&who("c")).unwrap().facts.observation,
        original
    );
    let (header, evidence) = from_lookup(&f.d, "terminal-import-c", 20);
    import(&mut f.d, header, &evidence, &storage::SystemEvidenceIo).unwrap();
    drop(evidence);
    assert_eq!(f.state().slot(&who("c")).unwrap().unknown_at, Some(20));
    let r = f.review_request("unknown-is-not-a-pass", ReviewDecision::Pass, 20);
    assert_eq!(
        f.service(
            &r,
            SemanticAuthorization::Verify(&grants.review),
            &storage::SystemEvidenceIo
        )
        .unwrap()
        .receipt
        .outcome,
        Outcome::Rejected
    );
    let path = f.d.f.dir.path().join("runtime-c.json");
    let mut c = read_owned(&path).unwrap();
    c["observation"]["observed_at_unix_ms"] = json!(30);
    write_owned(&path, &c);
    f.import(
        "c",
        "observation",
        "",
        "explicit-terminal-reconciliation",
        30,
    );
    assert!(f.state().slot(&who("c")).unwrap().unknown.is_none());
    assert_eq!(
        f.state()
            .slot(&who("c"))
            .unwrap()
            .facts
            .observation
            .as_ref()
            .unwrap()["observed_at_unix_ms"],
        30
    );
    let r = f.review_request(
        "explicit-pass-after-reconciliation",
        ReviewDecision::Pass,
        30,
    );
    assert_eq!(
        f.service(
            &r,
            SemanticAuthorization::Verify(&grants.review),
            &storage::SystemEvidenceIo
        )
        .unwrap()
        .receipt
        .outcome,
        Outcome::Recorded
    );
}
