use super::*;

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
        caller.host = Box::new(SourceABA {
            base: caller.host,
            twin,
            calls: calls.clone(),
            persistent,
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
    caller.host = Box::new(ReceiptHost {
        base: caller.host,
        profile,
        producer: qualified.then_some(reader_policy),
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
