use super::*;

pub(super) fn reporting_basis(f: &Flow, now: u64, age: u64) -> crate::native_delivery::wire::Basis {
    let guard = WorkspaceGuard::existing(f.d.f.dir.path(), Duration::ZERO).unwrap();
    progress_with_guard(
        f.d.f.dir.path(),
        &encode(&ProgressQuery {
            contract: CONTRACT.into(),
            authority_id: "authority".into(),
            batch_ref: f.d.f.batch.batch_ref.clone(),
            now_unix_ms: now,
            max_age_ms: age,
        })
        .unwrap(),
        &guard,
        f.d.f.engine.caller(),
    )
    .unwrap()
    .basis()
    .unwrap()
}

#[test]
fn reporting_basis_original_inclusive_horizon_and_query_time_stability() {
    let mut f = Flow::complete();
    let grants = f.grants();
    f.pass_accept(&grants);
    let history = f.state().decisions.clone();
    let first = reporting_basis(&f, 10, 240000);
    assert_eq!(first, reporting_basis(&f, 11, 240000));
    let boundary = reporting_basis(&f, 240000, 240000);
    assert_eq!(boundary.rows[2].verification_refs.len(), 1);
    assert_eq!(boundary.rows[2].human_decision_refs.len(), 1);
    let expired = reporting_basis(&f, 240001, 240000);
    assert!(expired.rows[2].verification_refs.is_empty());
    assert!(expired.rows[2].human_decision_refs.is_empty());
    assert!(
        expired.rows[2]
            .blockers
            .iter()
            .any(|s| s == "decision_expired")
    );
    assert_ne!(boundary, expired);
    assert_eq!(history, f.state().decisions);
}

#[test]
fn reporting_basis_causal_identical_hash_supersession_requires_fresh_human_operation() {
    let mut f = Flow::complete();
    let grants = f.grants();
    f.pass_accept(&grants);
    let initial = reporting_basis(&f, 10, 240000);
    let later = f.review_request("report-later-identical-pass", ReviewDecision::Pass, 10);
    let pass = f
        .service(
            &later,
            SemanticAuthorization::Verify(&grants.review),
            &storage::SystemEvidenceIo,
        )
        .unwrap();
    assert_eq!(f.state().decisions[0].0, f.state().decisions[2].0);
    let superseded = reporting_basis(&f, 10, 240000);
    assert_eq!(
        superseded.rows[2].verification_refs,
        initial.rows[2].verification_refs
    );
    assert!(superseded.rows[2].human_decision_refs.is_empty());
    assert!(
        superseded.rows[2]
            .blockers
            .iter()
            .any(|s| s == "decision_support_inapplicable")
    );
    assert_ne!(initial, superseded);
    let fresh = f.human_request(
        "report-fresh-human",
        HumanDecision::Accept,
        pass.receipt.record_ref,
        10,
    );
    f.service(
        &fresh,
        SemanticAuthorization::Human(&grants.human),
        &storage::SystemEvidenceIo,
    )
    .unwrap();
    assert_eq!(
        reporting_basis(&f, 10, 240000).rows[2]
            .human_decision_refs
            .len(),
        1
    );
    assert_eq!(f.state().decisions.len(), 4);
}

#[test]
fn reporting_basis_observation_revision_refresh_does_not_renew_decisions() {
    let mut f = Flow::complete();
    let grants = f.grants();
    f.pass_accept(&grants);
    let original = reporting_basis(&f, 10, 240000);
    let history = f.state().decisions.clone();
    let path = f.d.f.dir.path().join("runtime-d.json");
    let mut chain = read_owned(&path).unwrap();
    chain["observation"]["authority_revision"] = json!(100);
    write_owned(&path, &chain);
    f.import("d", "observation", "", "report-audit-refresh", 11);
    assert_eq!(original, reporting_basis(&f, 11, 240000));
    assert_eq!(history, f.state().decisions);
    // Each flow retains its own bounded import reservation; do not borrow it
    // for two new observations after all four roles have completed.
    let mut f = Flow::complete();
    let grants = f.grants();
    f.pass_accept(&grants);
    let history = f.state().decisions.clone();
    let path = f.d.f.dir.path().join("runtime-d.json");
    let mut chain = read_owned(&path).unwrap();
    chain["observation"]["authority_revision"] = json!(101);
    chain["observation"]["observed_at_unix_ms"] = json!(240001);
    write_owned(&path, &chain);
    let path = f.d.f.dir.path().join("flow-plans.json");
    let mut plans = read_owned(&path).unwrap();
    plans["d"]["checked"] = json!(240001);
    write_owned(&path, &plans);
    f.install();
    f.import("d", "observation", "", "report-expired-refresh", 240001);
    let expired = reporting_basis(&f, 240001, 240000);
    assert!(expired.rows[2].verification_refs.is_empty());
    assert!(expired.rows[2].human_decision_refs.is_empty());
    assert_eq!(history, f.state().decisions);
}

#[test]
fn reporting_basis_negative_and_deferred_decisions_keep_binding_not_positive_horizons() {
    let mut f = Flow::complete();
    let grants = f.grants();
    for (i, decision) in [ReviewDecision::Fail, ReviewDecision::Deferred]
        .into_iter()
        .enumerate()
    {
        let r = f.review_request(&format!("report-negative-{i}"), decision, 10);
        let result = f
            .service(
                &r,
                SemanticAuthorization::Verify(&grants.review),
                &storage::SystemEvidenceIo,
            )
            .unwrap();
        assert_eq!(result.receipt.outcome, Outcome::Recorded);
        assert_eq!(
            reporting_basis(&f, 240001, 240000).rows[2].verification_refs,
            vec![result.receipt.record_ref.unwrap()]
        );
    }
    let r = f.human_request("report-defer-human", HumanDecision::Deferred, None, 10);
    let result = f
        .service(
            &r,
            SemanticAuthorization::Human(&grants.human),
            &storage::SystemEvidenceIo,
        )
        .unwrap();
    assert_eq!(
        reporting_basis(&f, 240001, 240000).rows[2].human_decision_refs,
        vec![result.receipt.record_ref.unwrap()]
    );
}

#[test]
fn actual_guarded_reporting_adapter_preserves_four_roles_and_current_review_facts() {
    let mut f = Flow::complete();
    let grants = f.grants();
    f.pass_accept(&grants);
    let derive = |now| {
        let guard = WorkspaceGuard::existing(f.d.f.dir.path(), Duration::ZERO).unwrap();
        crate::handoff_reporting::native::derive_report(
            f.d.f.dir.path(),
            &encode(&ProgressQuery {
                contract: CONTRACT.into(),
                authority_id: "authority".into(),
                batch_ref: f.d.f.batch.batch_ref.clone(),
                now_unix_ms: now,
                max_age_ms: 240000,
            })
            .unwrap(),
            f.d.f.engine.caller(),
            &guard,
        )
        .unwrap()
    };
    let report = derive(10);
    assert_eq!(report.basis.rows.len(), 4);
    assert_eq!(report.basis.rows[2].verification_refs.len(), 1);
    assert_eq!(report.basis.rows[2].human_decision_refs.len(), 1);
    assert_eq!(report, derive(11));
    let expired = derive(240001);
    assert!(expired.basis.rows[2].human_decision_refs.is_empty());
    assert_ne!(report.logical_summary_key, expired.logical_summary_key);
}

struct SourceABA {
    base: Box<dyn CoordinationHost>,
    twin: Sources,
    calls: Rc<Cell<usize>>,
    persistent: bool,
}
impl CoordinationHost for SourceABA {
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
        if *c == who("a") {
            let n = self.calls.get() + 1;
            self.calls.set(n);
            if self.persistent || n == 2 {
                return Ok(SelectedSources {
                    resolver: &self.twin.resolver,
                    resolved: &self.twin.resolved,
                    check: &self.twin.check,
                });
            }
        }
        self.base.sources(c, r, t)
    }
}
#[test]
fn second_fresh_lookup_aba_cannot_publish_an_unpinned_snapshot() {
    for persistent in [false, true] {
        let mut f = Flow::complete();
        let grants = f.grants();
        let path = f.d.f.dir.path().join("runtime-a.json");
        let mut c = read_owned(&path).unwrap();
        c["observation"]["observed_at_unix_ms"] = json!(20);
        write_owned(&path, &c);
        f.import(
            "a",
            "observation",
            "",
            "fresh-observation-for-source-aba",
            20,
        );
        let mut plan = read_owned(&f.d.f.dir.path().join("flow-plans.json")).unwrap()["a"].clone();
        plan["checked"] = json!(20);
        let twin = selected(f.d.f.dir.path(), "a", &plan);
        let calls = Rc::new(Cell::new(0));
        let replacement = NativeCoordination::provision(dummy_caller(&f.d));
        let mut caller = std::mem::replace(&mut f.d.f.engine, replacement).into_caller();
        caller.host.map_inner(|base| {
            Box::new(SourceABA {
                base,
                twin,
                calls: calls.clone(),
                persistent,
            })
        });
        f.d.f.engine = NativeCoordination::provision(caller);
        let b = service::binding(&f.state(), &who("a")).unwrap();
        let r = req(
            "source-aba",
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
        let before = snapshot(f.d.f.dir.path());
        let usage = f.d.f.usage();
        let result = f.service(
            &r,
            SemanticAuthorization::Consume(&grants.contribution),
            &storage::SystemEvidenceIo,
        );
        if persistent {
            assert_eq!(result.unwrap().receipt.outcome, Outcome::Recorded);
            let state = f.state();
            let (_, record, checks) = state.consumptions.last().unwrap();
            assert_eq!(checks[0].checked_at_unix_ms, 20);
            assert_eq!(record.valid_until_unix_ms, 240020);
        } else {
            assert_eq!(result.unwrap_err().reason, Reason::SourceBlocked);
            assert_eq!(snapshot(f.d.f.dir.path()), before);
            assert_eq!(f.d.f.usage(), usage);
            assert_eq!(f.state().consumptions.len(), 2);
        }
        // One retained-data lookup and one publication pin check, never a
        // separate unpinned second lookup used to construct the stored record.
        assert_eq!(calls.get(), 2);
    }
}

#[test]
fn identical_pass_record_hash_at_later_causal_position_invalidates_acceptance() {
    let mut f = Flow::complete();
    let grants = f.grants();
    let (first, human) = f.pass_accept(&grants);
    let candidate = f.state().candidate.unwrap();
    let original = f.state().decisions.clone();
    let later = f.review_request("identical-later-pass", ReviewDecision::Pass, 10);
    assert_eq!(later.payload().unwrap(), first.payload().unwrap());
    let report = f
        .service(
            &later,
            SemanticAuthorization::Verify(&grants.review),
            &storage::SystemEvidenceIo,
        )
        .unwrap();
    assert_eq!(report.receipt.outcome, Outcome::Recorded);
    let state = f.state();
    assert_eq!(state.decisions[0].0, state.decisions[2].0);
    assert_eq!(state.decisions[0].1, state.decisions[2].1);
    assert_eq!(state.decisions[0], original[0]);
    assert_eq!(state.decisions[1], original[1]);
    assert!(!service::accepted(&state, &candidate, 10));
    let old = f
        .service(
            &human,
            SemanticAuthorization::Human(&grants.human),
            &storage::SystemEvidenceIo,
        )
        .unwrap();
    assert_eq!(old.receipt.outcome, Outcome::Recorded);
    assert_eq!(f.state().decisions.len(), 3);
    assert!(!service::accepted(&f.state(), &candidate, 10));
    let renewed = f.human_request(
        "explicit-accept-after-identical-pass",
        HumanDecision::Accept,
        report.receipt.record_ref,
        10,
    );
    assert_eq!(
        f.service(
            &renewed,
            SemanticAuthorization::Human(&grants.human),
            &storage::SystemEvidenceIo
        )
        .unwrap()
        .receipt
        .outcome,
        Outcome::Recorded
    );
    assert!(service::accepted(&f.state(), &candidate, 10));
    drop(grants);
    f = f.reopen();
    assert_eq!(f.state().decisions.len(), 4);
    assert!(service::accepted(&f.state(), &candidate, 10));
}

fn near_boundary(f: &mut Flow, width: usize) -> (Request, usize, usize) {
    let path = f.d.f.dir.path().join("flow-plans.json");
    let mut plans = read_owned(&path).unwrap();
    plans["c"]["governing_padding"] = json!(width);
    plans["d"] = json!({"revision":2,"checked":0,"rich":true,"governing_padding":width,"question":format!("Independently review full candidate {} against all selected requirements.",String::from_utf8(encode(f.state().candidate.as_ref().unwrap()).unwrap()).unwrap())});
    write_owned(&path, &plans);
    f.install();
    let state = f.state();
    let live =
        f.d.f
            .engine
            .caller()
            .host
            .sources(&who("d"), 2, 10)
            .unwrap();
    let packet = live.resolved.packet();
    let selection = Selection {
        packet_ref: serde_json::from_value(live.resolved.manifest()["packet_ref"].clone()).unwrap(),
        source_manifest_ref: live.resolved.manifest_ref().clone(),
        context_ref: ExactRef {
            id: "context-d".into(),
            sha256: packet["context_sha256"].as_str().unwrap().into(),
        },
        inputs_ref: ExactRef {
            id: "inputs-d".into(),
            sha256: packet["inputs_sha256"].as_str().unwrap().into(),
        },
        composition_vector_ref: state
            .slot(&who("c"))
            .unwrap()
            .selection
            .as_ref()
            .unwrap()
            .composition_vector_ref
            .clone(),
        candidate: state.candidate.clone(),
    };
    let r = req(
        "near-boundary-finalize",
        f.revision(),
        10,
        Control::FinalizeSlot(Box::new(FinalizeSlot {
            caller: who("d"),
            expected_assignment_revision: 1,
            selection,
        })),
    );
    let own: SourceCheckData = serde_json::from_value(live.check.data().clone()).unwrap();
    let old = service::completion_frame(&state, &r, &own, f.d.f.engine.caller(), "\\").unwrap();
    let worst =
        service::completion_frame(&state, &r, &own, f.d.f.engine.caller(), "\u{1}").unwrap();
    (
        r,
        encode(&old).unwrap().len(),
        encode(&worst).unwrap().len(),
    )
}
#[test]
fn near_boundary_source_aggregate_exposes_old_future_ref_padding_underestimate() {
    let mut f = Flow::new();
    let path = f.d.f.dir.path().join("flow-plans.json");
    let mut plans = read_owned(&path).unwrap();
    plans["rich_all"] = json!(true);
    for n in ["a", "b"] {
        plans[n]["rich"] = json!(true);
        plans[n]["governing_padding"] = json!(0);
    }
    write_owned(&path, &plans);
    f.install();
    f.finish_producers();
    f.reserve("d");
    let (mut lo, mut hi) = (0, 118);
    while lo < hi {
        let mid = (lo + hi) / 2;
        let (_, old, _) = near_boundary(&mut f, mid);
        if old <= LIMIT {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    let (r, old, worst) = near_boundary(&mut f, lo - 1);
    assert!(old <= LIMIT && worst > LIMIT);
    assert_eq!(worst - old, 2560);
    let usage = f.d.f.usage();
    let report = f.d.apply_with(&r, &storage::SystemEvidenceIo).unwrap();
    assert_eq!(report.receipt.reason, Some(Reason::StorageLimit));
    assert!(f.state().slot(&who("d")).unwrap().selection.is_none());
    assert!(!f.stores.contains_key("d"));
    assert_eq!(f.d.f.usage().reserved_frames, usage.reserved_frames);
    assert_eq!(f.d.f.usage().reserved, usage.reserved);
    println!(
        "ARC0036 near-boundary padding: old={old}, worst={worst}, limit={LIMIT}; verifier effects refused"
    );
}

struct Replies {
    root: PathBuf,
    binding: StoreBinding,
    reserve: Vec<u8>,
    admit: Vec<u8>,
    observation: Value,
}
impl SelectedRead for Replies {
    fn provenance(&self) -> Mode {
        Mode::Controlled
    }
    fn check_binding(&self, _: &File, b: &StoreBinding) -> crate::Result<()> {
        require(*b == self.binding, "reply_binding")?;
        let _guard = WorkspaceGuard::existing(&self.root, Duration::ZERO)?;
        Ok(())
    }
    fn read(
        &self,
        _: &File,
        _: &StoreBinding,
        operation: ReadOperation,
        request: &[u8],
    ) -> crate::Result<Vec<u8>> {
        let selector = crate::native_delivery::parse_json(request)?;
        match operation {
            ReadOperation::Lookup => Ok(if selector["target_operation"] == "reserve" {
                self.reserve.clone()
            } else {
                self.admit.clone()
            }),
            ReadOperation::Result => encode(
                &json!({"contract":codec::CONTRACT,"selector":selector,"outcome":"not_available","observation":self.observation,"seal_ref":null,"seal":null}),
            ),
            _ => Err(crate::Error("reply_unavailable")),
        }
    }
}
struct ReceiptHost {
    base: Box<dyn CoordinationHost>,
    profile: Box<NativeProfile>,
    producer: Option<ReceiptResponseProducer>,
}
impl ReceiptBoundAuthority for ReceiptHost {
    fn approve_receipt_producer(
        &self,
        p: &NativeProfile,
        _: &Value,
        producer: &ReceiptResponseProducer,
    ) -> crate::Result<()> {
        require(
            std::ptr::eq(p, self.profile.as_ref())
                && self
                    .producer
                    .as_ref()
                    .is_some_and(|expected| expected.same_source(producer)),
            "reply_source_enrollment",
        )
    }
}
impl CoordinationHost for ReceiptHost {
    fn authorize_control(&self, r: &Request, c: &Control) -> crate::Result<()> {
        self.base.authorize_control(r, c)
    }
    fn authorize_read(&self, a: &str) -> crate::Result<()> {
        self.base.authorize_read(a)
    }
    fn profile(&self, r: &ExactRef) -> crate::Result<&NativeProfile> {
        if self.profile.profile_ref() == &json!(r) {
            Ok(&self.profile)
        } else {
            self.base.profile(r)
        }
    }
    fn sources(&self, c: &Caller, r: u64, t: u64) -> crate::Result<SelectedSources<'_>> {
        self.base.sources(c, r, t)
    }
    fn admission_consent(&self, c: &Caller, r: u64) -> crate::Result<&dyn AdmissionConsent> {
        self.base.admission_consent(c, r)
    }
    fn receipt_response_bound(
        &self,
        p: &NativeProfile,
        r: &Value,
    ) -> crate::Result<ReceiptResponseBound> {
        if std::ptr::eq(p, self.profile.as_ref()) {
            self.producer
                .as_ref()
                .ok_or(crate::Error("reply_source_unqualified"))?
                .qualify(p, r, self)
        } else {
            self.base.receipt_response_bound(p, r)
        }
    }
}
fn large_request() -> (Flow, Value, Value, Value) {
    let mut f = Flow::new();
    let path = f.d.f.dir.path().join("flow-plans.json");
    let mut plans = read_owned(&path).unwrap();
    plans["a"]["large_rule"] = json!(true);
    fs::write(f.d.f.dir.path().join("a/a"), "\\".repeat(25000)).unwrap();
    write_owned(&path, &plans);
    f.install();
    f.d.initialize();
    f.declare("c");
    f.reserve("c");
    f.declare("a");
    f.reserve("a");
    let runtime = f.d.f.dir.path().join("runtime-a.json");
    let mut c = read_owned(&runtime).unwrap();
    let src =
        f.d.f
            .engine
            .caller()
            .host
            .sources(&who("a"), 1, 10)
            .unwrap();
    let vectors: Value = serde_json::from_str(include_str!(
        "../../../../../pilot-contract-v1-vectors.json"
    ))
    .unwrap();
    let mut request = vectors["chain"]["admit_request"].clone();
    request["caller"] = json!(who("a"));
    request["request_id"] = json!("admit-a");
    request["payload"]["reservation_ref"] = c["observation"]["reservation_ref"].clone();
    request["payload"]["assignment_revision"] = json!(1);
    for key in ["context_utf8", "context_sha256", "inputs", "inputs_sha256"] {
        request["payload"][key] = src.resolved.packet()[key].clone();
    }
    request["payload"]["policy"] = policy(roots(f.d.f.dir.path(), "a"));
    crate::coordination::wire::request(&request).unwrap();
    c["admit_request"] = request.clone();
    write_owned(&runtime, &c);
    f.install();
    let mut observation = c["observation"].clone();
    observation["authority_revision"] = json!(2);
    let receipt = json!({"contract":codec::CONTRACT,"operation":"admit","caller":who("a"),"request_id":"admit-a","request_sha256":codec::structured_hash("admit",&request).unwrap(),
        "authority_revision":2,"outcome":"rejected","reason":"r".repeat(80000),"facts":{"execution_authorized":false,"execution_id":null,"reservation_ref":request["payload"]["reservation_ref"]}});
    crate::coordination::wire::pair(&request, &receipt).unwrap();
    (f, request, receipt, observation)
}
fn install_replies(
    f: &mut Flow,
    request: &Value,
    receipt: &Value,
    observation: &Value,
    qualified: bool,
    reader_policy: ReceiptResponseProducer,
) {
    let c = read_owned(&f.d.f.dir.path().join("runtime-a.json")).unwrap();
    let producer = ReceiptResponseProducer::provision(vec!["r".repeat(80000)]).unwrap();
    let reserve = producer
        .encode_lookup(&c["reserve_receipt"], observation, None)
        .unwrap();
    let admit = producer.encode_lookup(receipt, observation, None).unwrap();
    let template =
        f.d.f
            .engine
            .caller()
            .host
            .profile(&f.d.f.pins[0].profile_ref)
            .unwrap();
    let binding = template.store_binding().clone();
    let data = template.data().clone();
    let reader: Box<dyn SelectedRead> = Box::new(Replies {
        root: f.d.f.dir.path().into(),
        binding: binding.clone(),
        reserve,
        admit,
        observation: observation.clone(),
    });
    let reader = if qualified {
        reader_policy.wrap(reader)
    } else {
        reader
    };
    let executables = ["coven", "djinn"].map(|name| {
        let file = File::open(f.d.f.dir.path().join(format!("{name}-a"))).unwrap();
        SelectedExecutable {
            identity: identity(&file).unwrap(),
            file,
            source_ref: rf(&format!("{name}-source")),
            build_ref: rf(name),
        }
    });
    let profile = Box::new(
        NativeProfile::provision(
            data,
            binding,
            File::open(f.d.f.dir.path().join("store-a")).unwrap(),
            executables,
            reader,
            AttemptSelection {
                reserve: c["reserve_request"].clone(),
                admit: Some(request.clone()),
                cancellations: vec![],
                source_manifest_ref: serde_json::from_value(c["source_manifest_ref"].clone())
                    .unwrap(),
            },
            Box::new(Approval),
        )
        .unwrap(),
    );
    let replacement = NativeCoordination::provision(dummy_caller(&f.d));
    let mut caller = std::mem::replace(&mut f.d.f.engine, replacement).into_caller();
    caller.host.map_inner(|base| {
        Box::new(ReceiptHost {
            base,
            profile,
            producer: qualified.then_some(reader_policy),
        })
    });
    f.d.f.engine = NativeCoordination::provision(caller);
}
#[test]
fn selected_large_admit_and_valid_large_negative_receipt_are_refused_before_prepare_success() {
    for qualified in [false, true] {
        let (mut f, request, receipt, observation) = large_request();
        let producer = ReceiptResponseProducer::provision(vec!["r".repeat(80000)]).unwrap();
        let reply = producer
            .encode_lookup(&receipt, &observation, None)
            .unwrap();
        assert!(reply.len() > 80000 && reply.len() < LIMIT);
        let old = json!({"request":{"payload":{"proof_selector":{"kind":"receipt","request":request}}},"record":{"payload":{"selector":{"kind":"receipt","request":request}}}});
        assert!(encode(&request).unwrap().len() > 100000);
        assert!(encode(&old).unwrap().len() + 32768 <= LIMIT);
        install_replies(
            &mut f,
            &request,
            &receipt,
            &observation,
            qualified,
            producer,
        );
        let profile =
            f.d.f
                .engine
                .caller()
                .host
                .profile(&f.d.f.pins[0].profile_ref)
                .unwrap();
        let evidence = NativeVerifier
            .verify(
                profile,
                ProofSelector::decode(
                    &encode(&json!({"kind":"receipt","request":request})).unwrap(),
                )
                .unwrap(),
                10,
            )
            .unwrap();
        assert_eq!(
            evidence.record()["receipt"]["reason"]
                .as_str()
                .unwrap()
                .len(),
            80000
        );
        let history = store::load(f.d.f.engine.caller()).unwrap();
        let header = ImportHeader {
            contract: CONTRACT.into(),
            authority_id: "authority".into(),
            request_id: "actual-oversize-stage".into(),
            expected_revision: f.revision(),
            at_unix_ms: 10,
            caller: who("a"),
            assignment_revision: 1,
            source_manifest_ref: serde_json::from_value(
                evidence.record()["source_manifest_ref"].clone(),
            )
            .unwrap(),
            profile_ref: f.d.f.pins[0].profile_ref.clone(),
        };
        let import_request = req(
            "actual-oversize-stage",
            f.revision(),
            10,
            Control::ImportNative(Box::new(ImportMetadata {
                header,
                proof_selector: evidence.record()["selector"].clone(),
                proof_key_ref: serde_json::from_value(evidence.proof_key_ref().clone()).unwrap(),
            })),
        );
        let record = StoredRecord {
            kind: "import_native".into(),
            payload: evidence.record().clone(),
            source_checks: vec![],
        };
        let k_receipt = Receipt {
            contract: CONTRACT.into(),
            authority_id: "authority".into(),
            request_id: import_request.request_id.clone(),
            request_sha256: reference(Domain::Request, &import_request).unwrap().sha256,
            revision: f.revision() + 1,
            outcome: Outcome::Recorded,
            reason: None,
            record_ref: Some(reference(Domain::Record, &record).unwrap()),
        };
        let actual = Frame {
            contract: CONTRACT.into(),
            authority_id: "authority".into(),
            revision: f.revision() + 1,
            previous_ref: history.tip,
            phase: Phase::Stage,
            request_ref: reference(Domain::Request, &import_request).unwrap(),
            request: Some(import_request),
            record: Some(record),
            receipt: Some(k_receipt),
            stage_ref: None,
            at_unix_ms: 10,
        };
        let actual_stage = encode(&actual).unwrap().len();
        assert!(actual_stage > LIMIT);
        let sha = codec::structured_hash("admit", &request).unwrap();
        let r = req(
            "large-prepare",
            f.revision(),
            10,
            Control::PrepareEffect(PrepareEffect {
                caller: who("a"),
                assignment_revision: 1,
                operation: PilotOperation::Admit,
                request_ref: ExactRef {
                    id: "admit-a".into(),
                    sha256: sha.clone(),
                },
                request_sha256: sha,
            }),
        );
        let before = f.d.f.usage();
        let report = f.d.apply_with(&r, &storage::SystemEvidenceIo).unwrap();
        assert_eq!(report.receipt.outcome, Outcome::Rejected);
        assert_eq!(
            report.receipt.reason,
            Some(if qualified {
                Reason::StorageLimit
            } else {
                Reason::ProfileUnqualified
            })
        );
        assert!(
            !f.state()
                .slot(&who("a"))
                .unwrap()
                .effects
                .iter()
                .any(|e| e.operation == PilotOperation::Admit)
        );
        assert!(f.state().slot(&who("a")).unwrap().facts.admission.is_none());
        assert!(!f.stores.contains_key("a"));
        let after = f.d.f.usage();
        assert_eq!(before.reserved, after.reserved);
        assert_eq!(before.reserved_frames, after.reserved_frames);
        assert_eq!(before.selected, after.selected);
        println!(
            "ARC0036 receipt bound: selected_request={}, valid_negative_reply={}, actual_stage={actual_stage}, qualified={qualified}, prepare={:?}",
            encode(&request).unwrap().len(),
            reply.len(),
            report.receipt.reason
        );
    }
}
#[test]
fn qualified_encoder_blocks_unapproved_reason_before_publication_and_read_guard_blocks_breach() {
    let (mut f, request, receipt, observation) = large_request();
    let producer = controlled_producer();
    assert!(
        producer
            .encode_lookup(&receipt, &observation, None)
            .is_err()
    );
    install_replies(&mut f, &request, &receipt, &observation, true, producer);
    let profile =
        f.d.f
            .engine
            .caller()
            .host
            .profile(&f.d.f.pins[0].profile_ref)
            .unwrap();
    let error = NativeVerifier
        .verify(
            profile,
            ProofSelector::decode(&encode(&json!({"kind":"receipt","request":request})).unwrap())
                .unwrap(),
            10,
        )
        .err()
        .unwrap();
    assert_eq!(error.code(), "receipt_response_conformance_breach");
    assert!(f.state().slot(&who("a")).unwrap().facts.admission.is_none());
}

fn reporting_snapshot(f: &Flow, now: u64, age: u64) -> KReportingSnapshot {
    let guard = WorkspaceGuard::existing(f.d.f.dir.path(), Duration::ZERO).unwrap();
    reporting_snapshot_with_guard(
        f.d.f.dir.path(),
        &encode(&ProgressQuery {
            contract: CONTRACT.into(),
            authority_id: "authority".into(),
            batch_ref: f.d.f.batch.batch_ref.clone(),
            now_unix_ms: now,
            max_age_ms: age,
        })
        .unwrap(),
        &guard,
        f.d.f.engine.caller(),
    )
    .unwrap()
}

#[test]
fn temporal_snapshot_decision_support_expires_inside_source_callback_before_rows_or_consent() {
    let mut f = Flow::complete();
    let grants = f.grants();
    f.pass_accept(&grants);
    let original = f.state().decisions.clone();
    let path = f.d.f.dir.path().join("flow-plans.json");
    let mut plans = read_owned(&path).unwrap();
    plans["c"]["checked"] = json!(20);
    plans["d"]["checked"] = json!(20);
    write_owned(&path, &plans);
    f.install();
    let pass = f.review_request(
        "temporal-fresh-pass-without-renewing-old-human",
        ReviewDecision::Pass,
        20,
    );
    assert_eq!(
        f.service(
            &pass,
            SemanticAuthorization::Verify(&grants.review),
            &storage::SystemEvidenceIo
        )
        .unwrap()
        .receipt
        .outcome,
        Outcome::Recorded
    );
    let history = f.state().decisions.clone();
    assert_eq!(&history[..2], original.as_slice());
    let before = reporting_snapshot(&f, 239999, 240000);
    assert!(before.valid_at(240000));
    assert!(!before.valid_at(240001));
    assert!(
        before
            .basis()
            .rows
            .iter()
            .all(|r| r.source_state == "current" && r.freshness == "fresh")
    );
    assert!(!before.basis().rows[2].verification_refs.is_empty());
    assert!(
        before.basis().rows[2]
            .blockers
            .iter()
            .any(|b| b == "decision_support_inapplicable")
    );
    let clock = ReportingClock::new(239999);
    let replacement = NativeCoordination::provision(dummy_caller(&f.d));
    let caller = std::mem::replace(&mut f.d.f.engine, replacement).into_caller();
    f.d.f.engine = NativeCoordination::provision(
        super::super::super::reporting_support::clock_caller(caller, clock.clone()),
    );
    let query = encode(&ProgressQuery {
        contract: CONTRACT.into(),
        authority_id: "authority".into(),
        batch_ref: f.d.f.batch.batch_ref.clone(),
        now_unix_ms: 239999,
        max_age_ms: 240000,
    })
    .unwrap();
    crate::handoff_reporting::native::run_temporal_fixture(
        23,
        f.d.f.dir.path(),
        f.d.f.engine.caller(),
        query,
        f.d.f.engine.caller().workspace.clone(),
        clock,
    );
    let expired = reporting_snapshot(&f, 240001, 240000);
    assert!(
        expired
            .basis()
            .rows
            .iter()
            .all(|r| r.source_state == "current" && r.freshness == "fresh")
    );
    assert!(expired.basis().rows[2].human_decision_refs.is_empty());
    assert!(
        expired.basis().rows[2]
            .blockers
            .iter()
            .any(|b| b == "decision_expired")
    );
    assert_ne!(before.basis(), expired.basis());
    assert_eq!(history, f.state().decisions);
}

#[test]
fn temporal_snapshot_captures_same_actual_tuple_once_and_keeps_original_horizons() {
    let mut f = Flow::complete();
    let grants = f.grants();
    f.pass_accept(&grants);
    let mut plan = read_owned(&f.d.f.dir.path().join("flow-plans.json")).unwrap()["a"].clone();
    plan["checked"] = json!(8);
    let twin = selected(f.d.f.dir.path(), "a", &plan);
    let calls = Rc::new(Cell::new(0));
    let replacement = NativeCoordination::provision(dummy_caller(&f.d));
    let mut caller = std::mem::replace(&mut f.d.f.engine, replacement).into_caller();
    // First callback returns A (checked 8); a second would return B (checked 10).
    struct Alternating(SourceABA);
    impl CoordinationHost for Alternating {
        fn authorize_control(&self, r: &Request, c: &Control) -> crate::Result<()> {
            self.0.base.authorize_control(r, c)
        }
        fn authorize_read(&self, a: &str) -> crate::Result<()> {
            self.0.base.authorize_read(a)
        }
        fn profile(&self, r: &ExactRef) -> crate::Result<&NativeProfile> {
            self.0.base.profile(r)
        }
        fn sources(&self, c: &Caller, r: u64, t: u64) -> crate::Result<SelectedSources<'_>> {
            if *c == who("a") {
                let n = self.0.calls.get() + 1;
                self.0.calls.set(n);
                if n == 1 {
                    return Ok(SelectedSources {
                        resolver: &self.0.twin.resolver,
                        resolved: &self.0.twin.resolved,
                        check: &self.0.twin.check,
                    });
                }
            }
            self.0.base.sources(c, r, t)
        }
    }
    caller.host.map_inner(|base| {
        Box::new(Alternating(SourceABA {
            base,
            twin,
            calls: calls.clone(),
            persistent: false,
        }))
    });
    f.d.f.engine = NativeCoordination::provision(caller);
    let snapshot = reporting_snapshot(&f, 10, 5);
    assert_eq!(calls.get(), 1);
    assert!(!snapshot.valid_at(9));
    assert!(snapshot.valid_at(11));
    assert!(snapshot.valid_at(13));
    assert!(!snapshot.valid_at(14));
    assert_eq!(snapshot.basis().rows.len(), 4);
    // Already stale original d checks remain diagnostics, not a zero lease.
    assert_eq!(snapshot.basis().rows[3].freshness, "stale");
    let refreshed = reporting_snapshot(&f, 10, 5);
    assert_eq!(calls.get(), 2);
    assert!(refreshed.valid_at(14));
    assert!(!snapshot.valid_at(14));
}

#[test]
fn temporal_snapshot_future_and_stale_rows_are_bounded_but_unbounded_source_errors_are_not() {
    crate::coordination::native::with_reporting_temporal_fixture(|root, caller, raw, _, clock| {
        let snapshot = |now| {
            let mut q: ProgressQuery = decode(&raw).unwrap();
            q.now_unix_ms = now;
            let guard = WorkspaceGuard::existing(root, Duration::ZERO).unwrap();
            reporting_snapshot_with_guard(root, &encode(&q).unwrap(), &guard, caller).unwrap()
        };
        let future = snapshot(5);
        assert!(future.valid_at(6));
        assert!(future.valid_at(9));
        assert!(!future.valid_at(10));
        assert_eq!(future.basis().rows[0].freshness, "future");
        let stale = snapshot(1001);
        assert!(stale.valid_at(1002));
        assert_eq!(stale.basis().rows.len(), 4);
        assert_eq!(stale.basis().rows[0].freshness, "stale");
        clock.calls.set(0);
        fs::remove_file(root.join("a/a")).unwrap();
        let unavailable = snapshot(900);
        assert_eq!(unavailable.basis().rows[0].source_state, "mismatch");
        assert_eq!(unavailable.basis().rows.len(), 4);
        assert!(!unavailable.valid_at(900));
        assert_eq!(clock.calls.get(), 1);
    });
}

#[test]
fn temporal_window_future_starts_inclusive_ends_stale_facts_and_safe_arithmetic() {
    let query = ProgressQuery {
        contract: CONTRACT.into(),
        authority_id: "authority".into(),
        batch_ref: rf("batch"),
        now_unix_ms: 10,
        max_age_ms: 5,
    };
    let state = State::default();
    let mut window = MaterialWindow::retained(&state, &query);
    window.start(20);
    assert_eq!(window.valid_through, 19);
    window.inclusive_end(12);
    assert_eq!(window.valid_through, 12);
    window.inclusive_end(9);
    assert_eq!(window.valid_through, 12);
    let mut future = MaterialWindow::retained(&state, &query);
    future.observation(15, 5);
    assert_eq!(future.valid_through, 14);
    let mut observation = MaterialWindow::retained(&state, &query);
    observation.observation(8, 5);
    assert_eq!(observation.valid_through, 13);
    let mut stale = MaterialWindow::retained(&state, &query);
    stale.observation(0, 5);
    assert_eq!(stale.valid_through, SAFE);
    let mut safe_query = query;
    safe_query.now_unix_ms = SAFE;
    let mut safe = MaterialWindow::retained(&state, &safe_query);
    safe.observation(SAFE, SAFE);
    assert_eq!(safe.valid_through, SAFE);
    assert!(safe.bounded);
}
