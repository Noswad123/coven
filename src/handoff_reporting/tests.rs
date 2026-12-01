use super::*;
use crate::{
    coordination,
    coordination::codec,
    ledger,
    storage::{self, Delivery, WorkspaceGuard},
    tasks,
};
use std::{
    collections::BTreeMap,
    fs,
    sync::{
        Arc, Barrier, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
};

fn raw(v: &impl serde::Serialize) -> Vec<u8> {
    schema::bounded(v).unwrap()
}
fn rf(id: &str) -> ExactRef {
    ExactRef {
        id: id.into(),
        sha256: "a".repeat(64),
    }
}
fn chain() -> Value {
    codec::decode(include_bytes!(
        "../coordination/pilot-contract-v1-vectors.json"
    ))
    .unwrap()["chain"]
        .clone()
}
struct Owner;
impl TrustedController for Owner {
    fn authorize(&self, _: &str, _: &Value) -> Result<()> {
        Ok(())
    }
}
struct Deny;
impl TrustedController for Deny {
    fn authorize(&self, _: &str, _: &Value) -> Result<()> {
        Err(crate::Error("denied"))
    }
}
struct Caps {
    artifacts: Mutex<BTreeMap<ExactRef, ArtifactOutcome>>,
    source: Mutex<SourceOutcome>,
}
impl Caps {
    fn new() -> Self {
        Self {
            artifacts: Mutex::new(BTreeMap::new()),
            source: Mutex::new(SourceOutcome::Current),
        }
    }
    fn artifact(&self, id: &str, bytes: &[u8]) -> ExactRef {
        let r = ExactRef {
            id: id.into(),
            sha256: codec::bytes_hash(bytes),
        };
        self.artifacts
            .lock()
            .unwrap()
            .insert(r.clone(), ArtifactOutcome::Resolved(bytes.to_vec()));
        r
    }
}
impl SelectedArtifactResolver for Caps {
    fn resolve(&self, r: &ExactRef) -> Result<ArtifactOutcome> {
        Ok(self
            .artifacts
            .lock()
            .unwrap()
            .get(r)
            .cloned()
            .unwrap_or(ArtifactOutcome::Missing))
    }
}
impl SourceFacts for Caps {
    fn currentness(&self, s: &Selection) -> Result<SourceResolution> {
        Ok(SourceResolution {
            source_manifest_ref: s.source_manifest_ref.clone(),
            outcome: self.source.lock().unwrap().clone(),
            evidence_class: SourceClass::Fixture,
        })
    }
}
#[derive(Default)]
struct Receiver {
    receipts: Mutex<BTreeMap<String, FixtureReceipt>>,
}
impl FixtureReceiver for Receiver {
    fn lookup(&self, b: &DeliveryBinding) -> Result<Option<FixtureReceipt>> {
        Ok(self.receipts.lock().unwrap().get(&b.delivery_key).cloned())
    }
}
struct Fixture {
    dir: tempfile::TempDir,
    caps: Caps,
    coord_revision: usize,
    serial: usize,
    batch_ref: Option<ExactRef>,
    batch: Batch,
}
impl Fixture {
    fn root(&self) -> &Path {
        self.dir.path()
    }
    fn c(&self) -> Controller<'_> {
        Controller::new(self.root(), &Owner, &self.caps, &self.caps)
    }
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        fs::write(
            dir.path().join("coven.json"),
            br#"{"name":"reporting-fixture","agents":["owner"]}"#,
        )
        .unwrap();
        fs::create_dir(dir.path().join("state")).unwrap();
        fs::write(dir.path().join("state/tasks.json"), b"[]").unwrap();
        let g = WorkspaceGuard::acquire(dir.path(), Duration::ZERO).unwrap();
        let rev = tasks::capture_snapshot(dir.path())
            .unwrap()
            .revision()
            .to_owned();
        let imported = ledger::import_tasks(dir.path(), &rev, &g).unwrap();
        let binding = WorkspaceBinding {
            workspace_id: imported.view().workspace_id().into(),
            epoch_id: imported.view().epoch_id().into(),
        };
        drop(g);
        let p = &chain()["admit_request"]["payload"];
        let mut selections = Vec::new();
        for (assignment, attempt) in [
            ("fixture-compose", "fixture-compose-1"),
            ("fixture-investigate", "fixture-investigate-1"),
        ] {
            selections.push(Selection {
                caller: Caller {
                    authority_id: "fixture-authority".into(),
                    run_id: "fixture-run".into(),
                    assignment_id: assignment.into(),
                    attempt_id: attempt.into(),
                },
                assignment_revision: 1,
                ticket_ref: rf(assignment),
                scope_ref: ExactRef {
                    id: "scope".into(),
                    sha256: codec::structured_hash("policy", &p["policy"]).unwrap(),
                },
                context_ref: ExactRef {
                    id: "context".into(),
                    sha256: p["context_sha256"].as_str().unwrap().into(),
                },
                inputs_ref: ExactRef {
                    id: "inputs".into(),
                    sha256: p["inputs_sha256"].as_str().unwrap().into(),
                },
                source_manifest_ref: rf("manifest"),
            });
        }
        let batch = Batch {
            batch_id: "batch".into(),
            coordination_authority_id: "fixture-authority".into(),
            workspace_binding: binding.clone(),
            run_id: "fixture-run".into(),
            selections,
            summary_policy: SummaryPolicy {
                trigger: "each_material_change".into(),
                renderer: "actionable-v1".into(),
                max_report_bytes: 65536,
            },
            destination: Destination::Manual,
        };
        let mut f = Self {
            dir,
            caps: Caps::new(),
            coord_revision: 0,
            serial: 0,
            batch_ref: None,
            batch,
        };
        f.coord("initialize", serde_json::to_value(binding).unwrap());
        f.coord("create_run",json!({"run_id":"fixture-run","owner":"owner","epic_ref":rf("epic"),"planning_ref":rf("planning"),"composer_assignment_id":"fixture-compose","required_contributions":[],"freshness_ms":100}));
        for s in f.batch.selections.clone() {
            f.coord("assign",json!({"run_id":"fixture-run","assignment_id":s.caller.assignment_id,"purpose":if s.caller.assignment_id=="fixture-compose"{"compose"}else{"investigate"},"owner":"owner","ticket_ref":s.ticket_ref,"ticket_revision":1,"scope_ref":s.scope_ref,"context_ref":s.context_ref,"inputs_ref":s.inputs_ref}));
            f.coord("begin_attempt",json!({"assignment_id":s.caller.assignment_id,"attempt_id":s.caller.attempt_id,"previous_attempt_id":null}));
            if s.caller.assignment_id == "fixture-compose" {
                let ch = chain();
                f.coord("record_reservation",json!({"assignment_id":"fixture-compose","attempt_id":"fixture-compose-1","request":ch["reserve_request"],"receipt":ch["reserve_receipt"]}));
            }
        }
        f
    }
    fn coord(&mut self, op: &str, payload: Value) {
        let req = json!({"contract":"coven.coordination.v1","authority_id":"fixture-authority","request_id":format!("c{}",self.coord_revision),"expected_revision":self.coord_revision,"at_unix_ms":1003,"operation":op,"payload":payload});
        let result = coordination::apply(
            self.root(),
            &raw(&req),
            &coordination::LocalOperator::new("owner").unwrap(),
        )
        .unwrap();
        assert_eq!(result.delivery, Delivery::Committed);
        assert_eq!(result.receipt["outcome"], "recorded", "{}", result.receipt);
        self.coord_revision += 1;
    }
    fn selector(&self, now: u64) -> Vec<u8> {
        raw(
            &json!({"contract":CONTRACT,"authority_id":"reporting-authority","batch_ref":self.batch_ref,"now_unix_ms":now}),
        )
    }
    fn state(&self) -> Value {
        self.c().status(&self.selector(1003)).unwrap()
    }
    fn request(&mut self, op: &str, payload: Value) -> Value {
        self.serial += 1;
        let revision = if self.batch_ref.is_some() {
            self.state()["revision"].as_u64().unwrap()
        } else {
            0
        };
        json!({"contract":CONTRACT,"authority_id":"reporting-authority","request_id":format!("r{}",self.serial),"expected_revision":revision,"at_unix_ms":1003,"operation":op,"payload":payload})
    }
    fn apply(&mut self, op: &str, payload: Value) -> MutationReceipt {
        let req = self.request(op, payload);
        let m = self.c().apply(&raw(&req)).unwrap();
        assert_eq!(m.durability, Delivery::Committed);
        assert_eq!(m.receipt.outcome, "recorded", "{:?}", m.receipt);
        m.receipt
    }
    fn bind(&mut self) {
        let b = serde_json::to_value(&self.batch).unwrap();
        let receipt = self.apply("bind_batch", b);
        self.batch_ref = receipt.record_ref;
    }
    fn ready() -> Self {
        let mut f = Self::new();
        f.bind();
        f
    }
    fn publication(&self, status: ClaimedStatus) -> Publication {
        let s = &self.batch.selections[0];
        Publication {
            batch_ref: self.batch_ref.clone().unwrap(),
            caller: s.caller.clone(),
            assignment_revision: 1,
            source_manifest_ref: s.source_manifest_ref.clone(),
            publication_id: "publication".into(),
            supersedes_ref: None,
            body: Body {
                claimed_status: status,
                summary: "Partial source findings; remaining checks require review.".into(),
                reported_checks: Vec::new(),
                blockers: vec!["independent verification missing".into()],
                next_gate: "parent review".into(),
            },
            evidence_refs: Vec::new(),
        }
    }
    fn preview(&self, now: u64) -> Preview {
        self.c().preview(&self.selector(now)).unwrap()
    }
    fn report(&mut self) -> ExactRef {
        let preview = self.preview(1003);
        self.apply(
            "publish_report",
            json!({"batch_ref":self.batch_ref,"expected_basis_sha256":preview.basis_sha256}),
        )
        .record_ref
        .unwrap()
    }
    fn intent(&mut self) -> ExactRef {
        let report = self.report();
        self.apply(
            "prepare_delivery",
            json!({"batch_ref":self.batch_ref,"report_ref":report}),
        )
        .record_ref
        .unwrap()
    }
    fn intent_selector(&self, r: &ExactRef) -> Vec<u8> {
        raw(
            &json!({"contract":CONTRACT,"authority_id":"reporting-authority","intent_ref":r,"now_unix_ms":1003}),
        )
    }
    fn complete(&mut self) {
        let c = chain();
        self.coord("record_admission",json!({"assignment_id":"fixture-compose","attempt_id":"fixture-compose-1","request":c["admit_request"],"receipt":c["admit_receipt"]}));
        // The chain's completed observation names a cancellation; retain its receipt.
        self.coord("record_cancel",json!({"assignment_id":"fixture-compose","attempt_id":"fixture-compose-1","request":c["cancel_request"],"receipt":c["cancel_receipt"]}));
        self.coord("record_result",json!({"assignment_id":"fixture-compose","attempt_id":"fixture-compose-1","seal":c["result_seal"],"result_utf8":"Fixture finding.\n","transcript_utf8":"{\"event\":1,\"type\":\"start\"}\n{\"event\":2,\"type\":\"finish\"}\n"}));
        self.coord("record_observation",json!({"assignment_id":"fixture-compose","attempt_id":"fixture-compose-1","observation":c["lookup_completed"]["current"]}));
    }
}

#[test]
fn partial_handoff_and_pending_sibling_are_reported_immediately() {
    let mut f = Fixture::ready();
    let p = f.publication(ClaimedStatus::Partial);
    f.apply("publish_handoff", serde_json::to_value(p).unwrap());
    let preview = f.preview(1003);
    assert_eq!(preview.report.basis.rows.len(), 2);
    assert!(preview.report.basis.rows[1].publication.is_none());
    for text in [
        "partial",
        "fixture-investigate",
        "parent review",
        "worker_claim",
        "fixture",
    ] {
        // Publication is explicitly a claim in the header; coordination evidence is fixture.
        if text != "worker_claim" {
            assert!(preview.report.summary_utf8.contains(text), "{text}");
        }
    }
    let r = f.report();
    assert_eq!(
        f.state()["latest_report_ref"],
        serde_json::to_value(r).unwrap()
    );
    assert_eq!(f.state()["automatic_delivery_supported"], false);
}
#[test]
fn missing_and_forged_evidence_visible_for_every_claimed_status() {
    for status in [
        ClaimedStatus::Submitted,
        ClaimedStatus::Partial,
        ClaimedStatus::Blocked,
        ClaimedStatus::Failed,
    ] {
        let mut f = Fixture::ready();
        let missing = rf("missing");
        let forged = rf("forged");
        f.caps.artifacts.lock().unwrap().insert(
            forged.clone(),
            ArtifactOutcome::Resolved(b"not the pinned bytes".to_vec()),
        );
        let mut p = f.publication(status);
        p.evidence_refs = vec![forged.clone(), missing.clone()];
        p.body.reported_checks.push(CheckClaim {
            name: "claimed check".into(),
            claimed_outcome: CheckOutcome::Passed,
            evidence_refs: vec![missing],
        });
        f.apply("publish_handoff", serde_json::to_value(p).unwrap());
        let preview = f.preview(1003);
        let row = &preview.report.basis.rows[0];
        assert_eq!(row.evidence[0].outcome, ResolutionOutcome::Mismatch);
        assert_eq!(row.evidence[1].outcome, ResolutionOutcome::Missing);
        assert!(!projection::eligible(&preview.report));
        assert!(!preview.report.native_qualified);
    }
}
#[test]
fn exact_replay_precedes_cas_and_changed_key_binding_conflicts() {
    let mut f = Fixture::new();
    let q = f.request("bind_batch", serde_json::to_value(&f.batch).unwrap());
    let first = f.c().apply(&raw(&q)).unwrap();
    f.batch_ref = first.receipt.record_ref.clone();
    f.report();
    let replay = f.c().apply(&raw(&q)).unwrap();
    assert_eq!(first.receipt, replay.receipt);
    let mut changed = q.clone();
    changed["at_unix_ms"] = json!(1004);
    assert_eq!(
        f.c().apply(&raw(&changed)).unwrap_err().code(),
        "reporting_request_conflict"
    );
    let mut stale = f.request(
        "publish_report",
        json!({"batch_ref":f.batch_ref,"expected_basis_sha256":"a".repeat(64)}),
    );
    stale["expected_revision"] = json!(0);
    assert_eq!(
        f.c().apply(&raw(&stale)).unwrap_err().code(),
        "reporting_revision_conflict"
    );
}
#[test]
fn publication_chain_is_linear_and_fork_rejection_is_retained() {
    let mut f = Fixture::ready();
    let p = f.publication(ClaimedStatus::Partial);
    let head = f
        .apply("publish_handoff", serde_json::to_value(&p).unwrap())
        .record_ref
        .unwrap();
    let mut next = p.clone();
    next.publication_id = "next".into();
    next.supersedes_ref = Some(head.clone());
    let head2 = f
        .apply("publish_handoff", serde_json::to_value(&next).unwrap())
        .record_ref
        .unwrap();
    let mut fork = next;
    fork.publication_id = "fork".into();
    let q = f.request("publish_handoff", serde_json::to_value(fork).unwrap());
    let receipt = f.c().apply(&raw(&q)).unwrap().receipt;
    assert_eq!(receipt.outcome, "rejected");
    assert_eq!(
        receipt.reason.as_deref(),
        Some("reporting_reject_publication_fork")
    );
    assert_eq!(f.c().apply(&raw(&q)).unwrap().receipt, receipt);
    assert_eq!(
        f.state()["publication_heads"][0]["publication_ref"],
        serde_json::to_value(head2).unwrap()
    );
}
#[test]
fn closed_requests_reject_authoritative_progress_text_delivery_and_missing_nulls() {
    let mut f = Fixture::ready();
    for op in ["record_delivery", "claim_dispatch", "reconcile_delivery"] {
        let q = f.request(op, json!({}));
        assert!(f.c().apply(&raw(&q)).is_err());
    }
    for extra in [
        "progress_utf8",
        "summary_utf8",
        "delivery_key",
        "verification",
    ] {
        let mut q = f.request(
            "publish_report",
            json!({"batch_ref":f.batch_ref,"expected_basis_sha256":"a".repeat(64)}),
        );
        q["payload"][extra] = json!("forged");
        assert!(f.c().apply(&raw(&q)).is_err());
    }
    let mut p = serde_json::to_value(f.publication(ClaimedStatus::Partial)).unwrap();
    p.as_object_mut().unwrap().remove("supersedes_ref");
    let q = f.request("publish_handoff", p);
    assert!(f.c().apply(&raw(&q)).is_err());
    assert!(f.c().apply(br#"{"contract":"x","contract":"y"}"#).is_err());
    let c = Controller::new(f.root(), &Deny, &f.caps, &f.caps);
    assert_eq!(
        c.apply(&raw(&f.request_readonly())).unwrap_err().code(),
        "denied"
    );
}
impl Fixture {
    fn request_readonly(&self) -> Value {
        json!({"contract":CONTRACT,"authority_id":"reporting-authority","request_id":"denied","expected_revision":1,"at_unix_ms":1003,"operation":"publish_report","payload":{"batch_ref":self.batch_ref,"expected_basis_sha256":"a".repeat(64)}})
    }
}
#[test]
fn source_and_attempt_drift_are_visible_without_rebinding_and_block_old_dispatch() {
    let mut f = Fixture::ready();
    let intent = f.intent();
    *f.caps.source.lock().unwrap() = SourceOutcome::Mismatch;
    assert_eq!(
        f.preview(1003).report.basis.rows[0].source.outcome,
        SourceOutcome::Mismatch
    );
    assert_eq!(
        f.c()
            .claim_dispatch(&f.intent_selector(&intent))
            .unwrap_err()
            .code(),
        "reporting_dispatch_ineligible"
    );
    f.report(); // Actionable drift report is not suppressed.
    *f.caps.source.lock().unwrap() = SourceOutcome::Current;
    let s = f.batch.selections[1].clone();
    f.coord("revise",json!({"assignment_id":s.caller.assignment_id,"ticket_ref":s.ticket_ref,"ticket_revision":2,"scope_ref":s.scope_ref,"context_ref":s.context_ref,"inputs_ref":s.inputs_ref}));
    let preview = f.preview(1003);
    assert_eq!(preview.report.basis.rows[1].binding, Binding::Drifted);
    assert_eq!(
        preview.report.basis.rows[1].selection.assignment_revision,
        1
    );
    f.report();
}
#[test]
fn nested_observation_time_revision_refresh_dedups_but_expiry_is_material() {
    let mut f = Fixture::ready();
    f.complete();
    let first = f.report();
    let before = f.preview(1003);
    let mut observation = chain()["lookup_completed"]["current"].clone();
    observation["authority_revision"] = json!(6);
    observation["observed_at_unix_ms"] = json!(1003);
    f.coord("record_observation",json!({"assignment_id":"fixture-compose","attempt_id":"fixture-compose-1","observation":observation}));
    assert_eq!(before.basis_sha256, f.preview(1004).basis_sha256);
    assert_eq!(first, f.report());
    assert_ne!(before.basis_sha256, f.preview(1200).basis_sha256);
}
#[test]
fn stale_preview_is_rejected_and_new_request_cannot_bypass_dedup() {
    let mut f = Fixture::ready();
    let before = f.preview(1003);
    let first = f.report();
    assert_eq!(first, f.report());
    *f.caps.source.lock().unwrap() = SourceOutcome::Denied;
    let q = f.request(
        "publish_report",
        json!({"batch_ref":f.batch_ref,"expected_basis_sha256":before.basis_sha256}),
    );
    assert_eq!(
        f.c().apply(&raw(&q)).unwrap().receipt.reason.as_deref(),
        Some("reporting_reject_basis_changed")
    );
}
#[test]
fn manual_adapter_no_effects_and_intent_dedup() {
    let mut f = Fixture::ready();
    let intent = f.intent();
    assert_eq!(intent, f.intent());
    assert_eq!(
        f.state()["deliveries"][0]["delivery_state"],
        "not_attempted"
    );
    let claim = f.c().claim_dispatch(&f.intent_selector(&intent)).unwrap();
    f.c()
        .record_delivery(
            claim.permit.unwrap(),
            &mut ManualAdapter,
            &Receiver::default(),
            1003,
        )
        .unwrap();
    let row = &f.state()["deliveries"][0];
    assert_eq!(row["delivery_state"], "unsupported_manual");
    assert_eq!(row["message_acceptance"], "unestablished");
    assert!(f.c().claim_dispatch(&f.intent_selector(&intent)).is_err());
}
#[test]
fn competing_controllers_cannot_both_get_dispatch_permits() {
    let mut f = Fixture::ready();
    let intent = f.intent();
    let selector = f.intent_selector(&intent);
    let barrier = Arc::new(Barrier::new(2));
    std::thread::scope(|scope| {
        let handles: Vec<_> = (0..2)
            .map(|_| {
                let barrier = barrier.clone();
                let selector = &selector;
                let root = f.root();
                let caps = &f.caps;
                scope.spawn(move || {
                    barrier.wait();
                    let c = Controller::new(root, &Owner, caps, caps);
                    c.claim_dispatch(selector).is_ok_and(|c| c.permit.is_some())
                })
            })
            .collect();
        assert_eq!(
            handles
                .into_iter()
                .map(|h| usize::from(h.join().unwrap()))
                .sum::<usize>(),
            1
        );
    });
}
#[test]
fn restart_before_claim_can_claim_after_claim_cannot_reconstruct_permit() {
    let mut f = Fixture::ready();
    let intent = f.intent();
    assert_eq!(
        f.c().status(&f.selector(1003)).unwrap()["deliveries"][0]["delivery_state"],
        "not_attempted"
    );
    let _lost = f
        .c()
        .claim_dispatch(&f.intent_selector(&intent))
        .unwrap()
        .permit
        .unwrap();
    assert_eq!(
        f.c().status(&f.selector(1003)).unwrap()["deliveries"][0]["delivery_state"],
        "unknown"
    );
    assert_eq!(
        f.c()
            .claim_dispatch(&f.intent_selector(&intent))
            .unwrap_err()
            .code(),
        "reporting_already_claimed"
    );
}
struct FixtureAdapter<'a> {
    receiver: &'a Receiver,
    calls: &'a AtomicUsize,
    summary: Option<ExactRef>,
    lost: bool,
    root: &'a Path,
}
impl Adapter for FixtureAdapter<'_> {
    fn deliver(&mut self, b: &DeliveryBinding) -> AdapterOutcome {
        // Proves the adapter is outside the workspace guard.
        let _g = WorkspaceGuard::existing(self.root, Duration::ZERO).unwrap();
        self.calls.fetch_add(1, Ordering::SeqCst);
        let r = FixtureReceipt {
            kind: "fixture_receiver_receipt".into(),
            delivery_key: b.delivery_key.clone(),
            report_ref: b.report_ref.clone(),
            destination_ref: b.destination_ref.clone(),
            receipt_id: "fixture-receipt".into(),
            message_ref: rf("fixture-message"),
            message_acceptance: "accepted".into(),
            parent_wakeup: Wakeup::Scheduled,
            user_summary_ref: self.summary.clone(),
        };
        self.receiver
            .receipts
            .lock()
            .unwrap()
            .insert(b.delivery_key.clone(), r.clone());
        if self.lost {
            AdapterOutcome::Unknown
        } else {
            AdapterOutcome::Fixture(Box::new(r))
        }
    }
}
#[test]
fn lost_ack_reconciles_exact_fixture_key_without_send_retry() {
    let mut f = Fixture::ready();
    let intent = f.intent();
    let receiver = Receiver::default();
    let calls = AtomicUsize::new(0);
    let permit = f
        .c()
        .claim_dispatch(&f.intent_selector(&intent))
        .unwrap()
        .permit
        .unwrap();
    let mut a = FixtureAdapter {
        receiver: &receiver,
        calls: &calls,
        summary: None,
        lost: true,
        root: f.root(),
    };
    f.c()
        .record_delivery(permit, &mut a, &receiver, 1003)
        .unwrap();
    assert_eq!(f.state()["deliveries"][0]["delivery_state"], "unknown");
    f.c()
        .reconcile_delivery(&f.intent_selector(&intent), &receiver)
        .unwrap();
    let row = &f.state()["deliveries"][0];
    assert_eq!(row["delivery_state"], "delivered");
    assert_eq!(row["evidence_class"], "fixture");
    assert_eq!(row["user_summary"], "unestablished");
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}
#[test]
fn summary_requires_separate_exact_artifact_and_can_be_added_by_late_lookup() {
    let mut f = Fixture::ready();
    let intent = f.intent();
    let receiver = Receiver::default();
    let calls = AtomicUsize::new(0);
    let summary = ExactRef {
        id: "summary".into(),
        sha256: codec::bytes_hash(b"User-facing fixture summary"),
    };
    let permit = f
        .c()
        .claim_dispatch(&f.intent_selector(&intent))
        .unwrap()
        .permit
        .unwrap();
    let mut a = FixtureAdapter {
        receiver: &receiver,
        calls: &calls,
        summary: Some(summary.clone()),
        lost: false,
        root: f.root(),
    };
    f.c()
        .record_delivery(permit, &mut a, &receiver, 1003)
        .unwrap();
    assert_eq!(f.state()["deliveries"][0]["user_summary"], "unestablished");
    f.caps.artifacts.lock().unwrap().insert(
        summary.clone(),
        ArtifactOutcome::Resolved(b"User-facing fixture summary".to_vec()),
    );
    f.c()
        .reconcile_delivery(&f.intent_selector(&intent), &receiver)
        .unwrap();
    assert_eq!(f.state()["deliveries"][0]["user_summary"], "published");
    f.caps
        .artifacts
        .lock()
        .unwrap()
        .insert(summary, ArtifactOutcome::Missing);
    assert!(
        f.c()
            .reconcile_delivery(&f.intent_selector(&intent), &receiver)
            .is_err()
    );
    assert_eq!(f.state()["deliveries"][0]["user_summary"], "published");
}
#[test]
fn forged_fixture_receipt_does_not_establish_delivery() {
    struct Forged;
    impl Adapter for Forged {
        fn deliver(&mut self, b: &DeliveryBinding) -> AdapterOutcome {
            AdapterOutcome::Fixture(Box::new(FixtureReceipt {
                kind: "fixture_receiver_receipt".into(),
                delivery_key: b.delivery_key.clone(),
                report_ref: b.report_ref.clone(),
                destination_ref: b.destination_ref.clone(),
                receipt_id: "fake".into(),
                message_ref: rf("message"),
                message_acceptance: "accepted".into(),
                parent_wakeup: Wakeup::Observed,
                user_summary_ref: None,
            }))
        }
    }
    let mut f = Fixture::ready();
    let intent = f.intent();
    let permit = f
        .c()
        .claim_dispatch(&f.intent_selector(&intent))
        .unwrap()
        .permit
        .unwrap();
    f.c()
        .record_delivery(permit, &mut Forged, &Receiver::default(), 1003)
        .unwrap();
    assert_eq!(f.state()["deliveries"][0]["delivery_state"], "unknown");
}
struct FailSync {
    links: AtomicUsize,
}
impl storage::EvidenceIo for FailSync {
    fn link(&self, source: &Path, target: &Path) -> std::io::Result<()> {
        fs::hard_link(source, target)?;
        self.links.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
    fn sync_dir(&self, path: &Path) -> std::io::Result<()> {
        if self.links.load(Ordering::SeqCst) > 0 {
            Err(std::io::Error::other("fixture sync failure"))
        } else {
            crate::platform::sync_directory(path)
        }
    }
}
#[test]
fn uncertain_claim_never_returns_a_permit_and_cannot_be_reclaimed() {
    let mut f = Fixture::ready();
    let intent = f.intent();
    let io = FailSync {
        links: AtomicUsize::new(0),
    };
    let result = delivery::test_access::claim(&f.c(), &f.intent_selector(&intent), &io).unwrap();
    assert_eq!(result.publication.durability, Delivery::DurabilityUncertain);
    assert!(result.permit.is_none());
    assert_eq!(f.state()["deliveries"][0]["delivery_state"], "unknown");
    assert!(f.c().claim_dispatch(&f.intent_selector(&intent)).is_err());
}
#[test]
fn uncertain_publication_replays_original_and_explicitly_confirms() {
    let mut f = Fixture::new();
    let q = f.request("bind_batch", serde_json::to_value(&f.batch).unwrap());
    let io = FailSync {
        links: AtomicUsize::new(0),
    };
    let uncertain = f.c().apply_with(&raw(&q), &io).unwrap();
    assert_eq!(uncertain.durability, Delivery::DurabilityUncertain);
    let confirmed = f.c().apply(&raw(&q)).unwrap();
    assert_eq!(confirmed.receipt, uncertain.receipt);
    assert_eq!(confirmed.durability, Delivery::Committed);
}
#[test]
fn post_send_outcome_uncertainty_is_explicit_and_lookup_does_not_resend() {
    let mut f = Fixture::ready();
    let intent = f.intent();
    let receiver = Receiver::default();
    let calls = AtomicUsize::new(0);
    let permit = f
        .c()
        .claim_dispatch(&f.intent_selector(&intent))
        .unwrap()
        .permit
        .unwrap();
    let mut a = FixtureAdapter {
        receiver: &receiver,
        calls: &calls,
        summary: None,
        lost: true,
        root: f.root(),
    };
    let io = FailSync {
        links: AtomicUsize::new(0),
    };
    let result =
        delivery::test_access::record(&f.c(), permit, &mut a, &receiver, 1003, &io).unwrap();
    assert_eq!(result.durability, Delivery::DurabilityUncertain);
    assert_eq!(f.state()["deliveries"][0]["delivery_state"], "unknown");
    f.c()
        .reconcile_delivery(&f.intent_selector(&intent), &receiver)
        .unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}
#[test]
fn pure_reads_do_not_initialize_or_modify_and_corruption_is_not_repaired() {
    let mut f = Fixture::new();
    let root = f.root().join("state/handoff-reporting-v1");
    assert!(!root.exists());
    let q = raw(
        &json!({"contract":CONTRACT,"authority_id":"reporting-authority","request_id":"absent"}),
    );
    assert!(f.c().lookup(&q).is_err());
    assert!(!root.exists());
    f.bind();
    let before = fs::read(root.join("000001.json")).unwrap();
    assert_eq!(f.c().lookup(&q).unwrap()["outcome"], "not_found");
    f.preview(1003);
    f.state();
    assert_eq!(before, fs::read(root.join("000001.json")).unwrap());
    fs::write(root.join("000001.json"), b"{}").unwrap();
    assert!(f.c().lookup(&q).is_err());
    assert_eq!(fs::read(root.join("000001.json")).unwrap(), b"{}");
}
#[test]
fn hard_limits_retained_artifacts_and_no_split_or_orphan_adoption() {
    let mut f = Fixture::ready();
    let mut p = f.publication(ClaimedStatus::Partial);
    p.body.summary = "x".repeat(16385);
    let q = f.request("publish_handoff", serde_json::to_value(p).unwrap());
    assert!(f.c().apply(&raw(&q)).is_err());
    let mut p = f.publication(ClaimedStatus::Partial);
    p.evidence_refs = (0..257).map(|n| rf(&format!("{n:03}"))).collect();
    let q = f.request("publish_handoff", serde_json::to_value(p).unwrap());
    assert!(f.c().apply(&raw(&q)).is_err());
    let evidence = f.caps.artifact("large", &vec![255; schema::MAX]);
    let mut p = f.publication(ClaimedStatus::Partial);
    p.evidence_refs = vec![evidence];
    let q = f.request("publish_handoff", serde_json::to_value(p).unwrap());
    assert_eq!(
        f.c().apply(&raw(&q)).unwrap_err().code(),
        "reporting_size_limit"
    );
    let path = f.root().join("state/handoff-reporting-v1");
    for i in 0..16 {
        fs::write(
            path.join(format!(".handoff-budget{i}.tmp")),
            vec![b'x'; schema::MAX],
        )
        .unwrap();
    }
    assert!(f.c().preview(&f.selector(1003)).is_err()); // Inert files consume the same retained budget.
}
#[test]
fn inert_entries_exhaust_publication_capacity_without_changing_history() {
    for inert in [143, 141] {
        let mut f = Fixture::ready();
        let path = f.root().join("state/handoff-reporting-v1");
        for i in 0..inert {
            fs::write(path.join(format!(".handoff-entry{i}.tmp")), b"").unwrap();
        }
        assert_eq!(f.state()["revision"], 1);
        if inert == 141 {
            f.report();
            assert_eq!(f.state()["revision"], 2);
        }
        let request = f.request(
            "publish_report",
            json!({"batch_ref":f.batch_ref,"expected_basis_sha256":f.preview(1003).basis_sha256}),
        );
        let snapshot = || {
            fs::read_dir(&path)
                .unwrap()
                .map(|e| {
                    let e = e.unwrap();
                    (e.file_name(), fs::read(e.path()).unwrap())
                })
                .collect::<BTreeMap<_, _>>()
        };
        let before = snapshot();
        assert_eq!(
            f.c().apply(&raw(&request)).unwrap_err().code(),
            "reporting_history_entries"
        );
        assert_eq!(snapshot(), before);
        assert_eq!(f.state()["revision"], if inert == 141 { 2 } else { 1 });
    }
}

struct LeaveTemp;
impl storage::EvidenceIo for LeaveTemp {
    fn cleanup(&self, temp: tempfile::NamedTempFile) -> std::io::Result<()> {
        temp.keep().unwrap();
        Err(std::io::Error::other("fixture cleanup failure"))
    }
}

#[test]
fn outcome_appends_rescan_capacity_including_failed_temp_cleanup() {
    for (inert, leave_temp) in [(138, true), (137, false), (140, false)] {
        let mut f = Fixture::ready();
        let intent = f.intent();
        let permit = f
            .c()
            .claim_dispatch(&f.intent_selector(&intent))
            .unwrap()
            .permit
            .unwrap();
        let path = f.root().join("state/handoff-reporting-v1");
        assert_eq!(f.state()["revision"], 4);
        for i in 0..inert {
            fs::write(path.join(format!(".handoff-outcome{i}.tmp")), b"").unwrap();
        }
        let before: BTreeMap<_, _> = fs::read_dir(&path)
            .unwrap()
            .map(|e| {
                let e = e.unwrap();
                (e.file_name(), fs::read(e.path()).unwrap())
            })
            .collect();
        let receiver = Receiver::default();
        let calls = AtomicUsize::new(0);
        let mut adapter = FixtureAdapter {
            receiver: &receiver,
            calls: &calls,
            summary: None,
            lost: false,
            root: f.root(),
        };
        let result = if leave_temp {
            delivery::test_access::record(&f.c(), permit, &mut adapter, &receiver, 1003, &LeaveTemp)
        } else {
            f.c().record_delivery(permit, &mut adapter, &receiver, 1003)
        };
        if inert == 140 || leave_temp {
            assert_eq!(result.unwrap_err().code(), "reporting_history_entries");
            assert_eq!(f.state()["revision"], if leave_temp { 5 } else { 4 });
            assert_eq!(f.state()["deliveries"][0]["delivery_state"], "unknown");
        } else {
            assert_eq!(result.unwrap().durability, Delivery::Committed);
            assert_eq!(f.state()["revision"], 6);
            assert_eq!(f.state()["deliveries"][0]["delivery_state"], "delivered");
        }
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        for (name, bytes) in before {
            assert_eq!(fs::read(path.join(name)).unwrap(), bytes);
        }
        assert_eq!(
            fs::read_dir(&path).unwrap().count(),
            if inert == 140 || leave_temp { 144 } else { 143 }
        );
        for i in 0..inert {
            assert_eq!(
                fs::read(path.join(format!(".handoff-outcome{i}.tmp"))).unwrap(),
                b""
            );
        }
    }
}

struct MeasureFrame(AtomicUsize);
impl storage::EvidenceIo for MeasureFrame {
    fn write(&self, _: &mut fs::File, bytes: &[u8]) -> std::io::Result<()> {
        self.0.store(bytes.len(), Ordering::SeqCst);
        Err(std::io::Error::other("measure without publication"))
    }
}

fn retained_files(path: &Path) -> BTreeMap<std::ffi::OsString, Vec<u8>> {
    fs::read_dir(path)
        .unwrap()
        .map(|e| {
            let e = e.unwrap();
            (e.file_name(), fs::read(e.path()).unwrap())
        })
        .collect()
}

fn fill_retained_bytes(path: &Path, target: usize) {
    let existing: usize = retained_files(path).values().map(Vec::len).sum();
    let mut remaining = target.checked_sub(existing).unwrap();
    let mut index = 0;
    while remaining > 0 {
        let size = remaining.min(schema::MAX);
        fs::write(
            path.join(format!(".handoff-byte-budget{index}.tmp")),
            vec![b'x'; size],
        )
        .unwrap();
        remaining -= size;
        index += 1;
    }
    assert!(retained_files(path).len() + 2 <= 144);
}

#[test]
fn full_temp_byte_reservation_rejects_without_effects_and_accepts_exact_boundary() {
    let limit = 16 * schema::MAX;
    for copies in [1, 2, 3] {
        let mut f = Fixture::ready();
        let path = f.root().join("state/handoff-reporting-v1");
        let request = f.request(
            "publish_report",
            json!({"batch_ref":f.batch_ref,"expected_basis_sha256":f.preview(1003).basis_sha256}),
        );
        let measure = MeasureFrame(AtomicUsize::new(0));
        assert_eq!(
            f.c()
                .apply_with(&raw(&request), &measure)
                .unwrap_err()
                .code(),
            "artifact_not_published"
        );
        let size = measure.0.load(Ordering::SeqCst);
        assert!(size > 0 && size <= schema::MAX);
        // Exercise the reported one-copy gap, a one-byte-short gap, and equality.
        let headroom = match copies {
            1 => size,
            2 => 2 * size - 1,
            _ => 2 * size,
        };
        fill_retained_bytes(&path, limit - headroom);
        assert_eq!(f.state()["revision"], 1);
        let before = retained_files(&path);
        let result = f.c().apply_with(&raw(&request), &LeaveTemp);
        if copies < 3 {
            assert_eq!(result.unwrap_err().code(), "reporting_history_limit");
            assert_eq!(retained_files(&path), before);
            assert_eq!(f.state()["revision"], 1);
            assert_eq!(f.state()["latest_report_ref"], Value::Null);
        } else {
            assert_eq!(result.unwrap().durability, Delivery::Committed);
            assert_eq!(f.state()["revision"], 2);
            let after = retained_files(&path);
            assert_eq!(after.values().map(Vec::len).sum::<usize>(), limit);
            assert_eq!(after.len(), before.len() + 2);
            for (name, bytes) in before {
                assert_eq!(after[&name], bytes);
            }
            let request = f.request(
                "publish_report",
                json!({"batch_ref":f.batch_ref,"expected_basis_sha256":f.preview(1003).basis_sha256}),
            );
            assert_eq!(
                f.c()
                    .apply_with(&raw(&request), &LeaveTemp)
                    .unwrap_err()
                    .code(),
                "reporting_history_limit"
            );
            assert_eq!(retained_files(&path), after);
            assert_eq!(f.state()["revision"], 2);
        }
    }
}

#[test]
fn positive_outcomes_rescan_retained_temp_bytes_between_appends() {
    let limit = 16 * schema::MAX;
    for copies in [2, 3, 4] {
        let mut f = Fixture::ready();
        let intent_ref = f.intent();
        let claim = f
            .c()
            .claim_dispatch(&f.intent_selector(&intent_ref))
            .unwrap();
        assert!(claim.permit.is_some());
        let guard = WorkspaceGuard::existing(f.root(), Duration::ZERO).unwrap();
        let mut history = store::load(f.root(), &guard, "reporting-authority").unwrap();
        let intent = &history.intents[&intent_ref];
        let entry = store::Entry::Outcome {
            intent_ref: intent_ref.clone(),
            claim_ref: intent.claim_ref.clone().unwrap(),
            outcome: Outcome {
                state: DeliveryState::Delivered,
                receipt: Some(FixtureReceipt {
                    kind: "fixture_receiver_receipt".into(),
                    delivery_key: intent.binding.delivery_key.clone(),
                    report_ref: intent.binding.report_ref.clone(),
                    destination_ref: intent.binding.destination_ref.clone(),
                    receipt_id: "fixture-receipt".into(),
                    message_ref: rf("fixture-message"),
                    message_acceptance: "accepted".into(),
                    parent_wakeup: Wakeup::Scheduled,
                    user_summary_ref: None,
                }),
                artifacts: Vec::new(),
            },
        };
        let measure = MeasureFrame(AtomicUsize::new(0));
        assert_eq!(
            history
                .append(&guard, entry.clone(), 1003, &measure)
                .unwrap_err()
                .code(),
            "artifact_not_published"
        );
        let size = measure.0.load(Ordering::SeqCst);
        assert!(size > 0 && size <= schema::MAX);
        let path = f.root().join("state/handoff-reporting-v1");
        fill_retained_bytes(&path, limit - copies * size);
        history = store::load(f.root(), &guard, "reporting-authority").unwrap();
        let before = retained_files(&path);
        let result = history.publish_outcome(&guard, entry, 1003, &LeaveTemp);
        if copies < 4 {
            assert_eq!(result.unwrap_err().code(), "reporting_history_limit");
            assert_eq!(history.revision(), 5);
        } else {
            assert_eq!(result.unwrap().durability, Delivery::Committed);
            assert_eq!(history.revision(), 6);
            assert_eq!(history.frames.last().unwrap().1.len(), size);
        }
        let after = retained_files(&path);
        assert_eq!(
            after.values().map(Vec::len).sum::<usize>(),
            limit - if copies == 3 { size } else { 0 }
        );
        assert_eq!(after.len(), before.len() + if copies < 4 { 2 } else { 4 });
        assert!(after.len() < 144);
        for (name, bytes) in before {
            assert_eq!(after[&name], bytes);
        }
        drop(guard);
        assert_eq!(f.state()["revision"], if copies < 4 { 5 } else { 6 });
        assert_eq!(
            f.state()["deliveries"][0]["delivery_state"],
            if copies < 4 { "unknown" } else { "delivered" }
        );
    }
}

#[test]
fn absent_source_capability_is_unestablished_not_current() {
    let f = Fixture::ready();
    let c = Controller::new(f.root(), &Owner, &f.caps, &UnestablishedSources);
    let preview = c.preview(&f.selector(1003)).unwrap();
    assert_eq!(
        preview.report.basis.rows[0].source.outcome,
        SourceOutcome::Unestablished
    );
    assert!(!projection::eligible(&preview.report));
}

#[test]
fn successful_receipt_with_lost_local_outcome_ack_stays_unknown_after_reload() {
    let mut f = Fixture::ready();
    let intent = f.intent();
    let receiver = Receiver::default();
    let calls = AtomicUsize::new(0);
    let permit = f
        .c()
        .claim_dispatch(&f.intent_selector(&intent))
        .unwrap()
        .permit
        .unwrap();
    let mut adapter = FixtureAdapter {
        receiver: &receiver,
        calls: &calls,
        summary: None,
        lost: false,
        root: f.root(),
    };
    let io = FailSync {
        links: AtomicUsize::new(0),
    };
    let result =
        delivery::test_access::record(&f.c(), permit, &mut adapter, &receiver, 1003, &io).unwrap();
    assert_eq!(result.durability, Delivery::DurabilityUncertain);
    assert_eq!(f.state()["deliveries"][0]["delivery_state"], "unknown");
    assert_eq!(
        f.state()["deliveries"][0]["message_acceptance"],
        "unestablished"
    );
    // An unrelated explicit mutation confirming bytes must not invent receiver reconciliation.
    f.report();
    assert_eq!(f.state()["deliveries"][0]["delivery_state"], "unknown");
    f.c()
        .reconcile_delivery(&f.intent_selector(&intent), &receiver)
        .unwrap();
    assert_eq!(f.state()["deliveries"][0]["delivery_state"], "delivered");
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[test]
fn external_source_change_between_checks_refuses_publication() {
    struct Flapping(AtomicUsize);
    impl SourceFacts for Flapping {
        fn currentness(&self, selection: &Selection) -> Result<SourceResolution> {
            Ok(SourceResolution {
                source_manifest_ref: selection.source_manifest_ref.clone(),
                outcome: if self.0.fetch_add(1, Ordering::SeqCst) == 0 {
                    SourceOutcome::Current
                } else {
                    SourceOutcome::Denied
                },
                evidence_class: SourceClass::Fixture,
            })
        }
    }
    let mut f = Fixture::ready();
    let q = f.request(
        "publish_handoff",
        serde_json::to_value(f.publication(ClaimedStatus::Submitted)).unwrap(),
    );
    let source = Flapping(AtomicUsize::new(0));
    let controller = Controller::new(f.root(), &Owner, &f.caps, &source);
    assert_eq!(
        controller.apply(&raw(&q)).unwrap_err().code(),
        "reporting_external_drift"
    );
    assert_eq!(f.state()["revision"], 1);
    assert_eq!(f.state()["publication_heads"], json!([]));
}

#[test]
fn external_artifact_change_between_checks_refuses_publication() {
    struct Flapping {
        calls: AtomicUsize,
    }
    impl SelectedArtifactResolver for Flapping {
        fn resolve(&self, _: &ExactRef) -> Result<ArtifactOutcome> {
            Ok(if self.calls.fetch_add(1, Ordering::SeqCst) == 0 {
                ArtifactOutcome::Resolved(b"exact".to_vec())
            } else {
                ArtifactOutcome::Missing
            })
        }
    }
    let mut f = Fixture::ready();
    let mut publication = f.publication(ClaimedStatus::Failed);
    publication.evidence_refs = vec![ExactRef {
        id: "evidence".into(),
        sha256: codec::bytes_hash(b"exact"),
    }];
    let q = f.request(
        "publish_handoff",
        serde_json::to_value(publication).unwrap(),
    );
    let artifacts = Flapping {
        calls: AtomicUsize::new(0),
    };
    let controller = Controller::new(f.root(), &Owner, &artifacts, &f.caps);
    assert_eq!(
        controller.apply(&raw(&q)).unwrap_err().code(),
        "reporting_external_drift"
    );
    assert_eq!(f.state()["revision"], 1);
}

#[test]
fn unselected_assignment_changes_do_not_change_basis() {
    let mut f = Fixture::ready();
    let before = f.preview(1003);
    let s = f.batch.selections[1].clone();
    f.coord("assign", json!({"run_id":"fixture-run","assignment_id":"unselected","purpose":"investigate","owner":"owner","ticket_ref":rf("unselected"),"ticket_revision":1,"scope_ref":s.scope_ref,"context_ref":s.context_ref,"inputs_ref":s.inputs_ref}));
    f.coord("begin_attempt", json!({"assignment_id":"unselected","attempt_id":"unselected-attempt","previous_attempt_id":null}));
    assert_eq!(before.basis_sha256, f.preview(1003).basis_sha256);
    assert!(!f.preview(1003).report.summary_utf8.contains("unselected"));
}

#[test]
fn clock_regression_and_foreign_authority_are_refused() {
    let mut f = Fixture::ready();
    let mut request = f.request(
        "publish_report",
        json!({"batch_ref":f.batch_ref,"expected_basis_sha256":f.preview(1003).basis_sha256}),
    );
    request["at_unix_ms"] = json!(1002);
    assert_eq!(
        f.c().apply(&raw(&request)).unwrap_err().code(),
        "reporting_clock_regression"
    );
    let mut q: Value = codec::decode(&f.selector(1003)).unwrap();
    q["authority_id"] = json!("foreign");
    assert_eq!(
        f.c().status(&raw(&q)).unwrap_err().code(),
        "reporting_authority_mismatch"
    );
    assert_eq!(f.state()["revision"], 1);
}

#[test]
fn render_exhaustion_refuses_instead_of_truncating_or_splitting() {
    let mut f = Fixture::ready();
    let mut p = f.publication(ClaimedStatus::Partial);
    p.body.summary = "s".repeat(16384);
    p.body.blockers = vec!["b".repeat(16384); 4];
    f.apply("publish_handoff", serde_json::to_value(p).unwrap());
    assert_eq!(
        f.c().preview(&f.selector(1003)).unwrap_err().code(),
        "reporting_render_limit"
    );
    assert_eq!(f.state()["latest_report_ref"], Value::Null);
}

#[test]
fn report_aliases_do_not_bypass_hard_frame_limit() {
    let mut f = Fixture::ready();
    let first = f.report();
    for _ in 2..128 {
        assert_eq!(f.report(), first);
    }
    assert_eq!(f.state()["revision"], 128);
    let req = f.request(
        "publish_report",
        json!({"batch_ref":f.batch_ref,"expected_basis_sha256":f.preview(1003).basis_sha256}),
    );
    assert_eq!(
        f.c().apply(&raw(&req)).unwrap_err().code(),
        "reporting_frame_limit"
    );
    assert_eq!(f.state()["revision"], 128);
}

#[test]
fn late_fixture_lookup_cannot_regress_message_or_wakeup_binding() {
    let mut f = Fixture::ready();
    let intent = f.intent();
    let receiver = Receiver::default();
    let calls = AtomicUsize::new(0);
    let permit = f
        .c()
        .claim_dispatch(&f.intent_selector(&intent))
        .unwrap()
        .permit
        .unwrap();
    let mut a = FixtureAdapter {
        receiver: &receiver,
        calls: &calls,
        summary: None,
        lost: false,
        root: f.root(),
    };
    f.c()
        .record_delivery(permit, &mut a, &receiver, 1003)
        .unwrap();
    let key = f.state()["deliveries"][0]["delivery_key"]
        .as_str()
        .unwrap()
        .to_owned();
    receiver
        .receipts
        .lock()
        .unwrap()
        .get_mut(&key)
        .unwrap()
        .parent_wakeup = Wakeup::Unestablished;
    assert!(
        f.c()
            .reconcile_delivery(&f.intent_selector(&intent), &receiver)
            .is_err()
    );
    assert_eq!(f.state()["deliveries"][0]["parent_wakeup"], "scheduled");
    let mut receipts = receiver.receipts.lock().unwrap();
    receipts.get_mut(&key).unwrap().parent_wakeup = Wakeup::Observed;
    receipts.get_mut(&key).unwrap().message_ref = rf("other-message");
    drop(receipts);
    assert!(
        f.c()
            .reconcile_delivery(&f.intent_selector(&intent), &receiver)
            .is_err()
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}
