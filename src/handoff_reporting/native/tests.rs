use super::*;
use n::WireData;
use serde_json::{Value, json};

fn node(name: &str) -> Value {
    let fixture: Value = serde_json::from_slice(include_bytes!(
        "../../native_delivery/native-delivery-contract-v1-vectors.json"
    ))
    .unwrap();
    fixture["structured"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["name"] == name)
        .unwrap_or_else(|| panic!("missing {name}"))["payload"]
        .clone()
}
pub(in crate::handoff_reporting::native) fn fixture<T: WireData>(name: &str) -> T {
    n::decode(&encode(&node(name)).unwrap()).unwrap()
}

pub(in crate::handoff_reporting::native) fn prepared() -> Prepare {
    let vectors: Value = serde_json::from_slice(include_bytes!(
        "../../native_delivery/native-delivery-contract-v1-vectors.json"
    ))
    .unwrap();
    let report_name = vectors["structured"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["kind"] == "report")
        .unwrap()["name"]
        .as_str()
        .unwrap();
    let receive_name = vectors["structured"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["kind"] == "binding")
        .unwrap()["name"]
        .as_str()
        .unwrap();
    Prepare {
        report: fixture(report_name),
        receive: fixture(receive_name),
    }
}
fn request() -> types::Request {
    types::Request {
        contract: CONTRACT.into(),
        authority_id: "authority".into(),
        request_id: "prepare".into(),
        expected_revision: 0,
        at_unix_ms: 10,
        operation: Operation::Prepare(Box::new(prepared())),
    }
}

#[test]
fn journal_request_is_closed_required_bounded_and_has_exact_four_operations() {
    let r = request();
    let raw = r.canonical_bytes().unwrap();
    assert_eq!(types::Request::decode(&raw).unwrap(), r);
    for key in [
        "contract",
        "authority_id",
        "request_id",
        "expected_revision",
        "at_unix_ms",
        "operation",
        "payload",
    ] {
        let mut v = serde_json::to_value(&r).unwrap();
        v.as_object_mut().unwrap().remove(key);
        assert!(types::Request::decode(&encode(&v).unwrap()).is_err());
    }
    for (key, value) in [
        ("extra", json!(null)),
        ("operation", json!("checkpoint")),
        ("expected_revision", json!(SAFE + 1)),
        ("authority_id", json!("has space")),
    ] {
        let mut v = serde_json::to_value(&r).unwrap();
        v[key] = value;
        assert!(types::Request::decode(&encode(&v).unwrap_or_default()).is_err());
    }
    for raw in [
        b"{\"x\":0,\"x\":1}".as_slice(),
        b"{\"x\":-0}",
        b"{\"x\":1e0}",
    ] {
        assert!(types::Request::decode(raw).is_err());
    }
    let reference = reference(Domain::Intent, &prepared()).unwrap();
    for operation in [
        Operation::Claim(IntentSelector {
            intent_ref: reference.clone(),
        }),
        Operation::Reconcile(IntentSelector {
            intent_ref: reference.clone(),
        }),
        Operation::Record(RecordOutcome {
            intent_ref: reference,
            evidence_ref: None,
            state: RecordState::Unknown,
        }),
    ] {
        let mut r = r.clone();
        r.operation = operation;
        assert_eq!(
            types::Request::decode(&r.canonical_bytes().unwrap()).unwrap(),
            r
        );
    }
}

#[test]
fn journal_acyclic_record_receipt_frame_and_immutable_intent_preimage() {
    let p = prepared();
    let r = request();
    let mut intent = Intent {
        report: p.report,
        receive: p.receive,
        binding_sha256: String::new(),
        state: State::Prepared,
        claim: None,
        evidence_refs: vec![],
    };
    intent.binding_sha256 = n_hash(n::DeliveryDomain::Binding, &intent.receive).unwrap();
    schema::intent(&intent).unwrap();
    let frozen = intent.reference().unwrap();
    intent.state = State::Claimed;
    intent.claim = Some(ReportClaim {
        intent_ref: frozen.clone(),
        owner_generation: "owner".into(),
        secret_sha256: "a".repeat(64),
    });
    schema::intent(&intent).unwrap();
    assert_eq!(intent.reference().unwrap(), frozen);
    let claim_ref = reference(Domain::Claim, intent.claim.as_ref().unwrap()).unwrap();
    intent.state = State::Prepared;
    intent.claim = None;
    let record = types::Record {
        request: r.clone(),
        intent,
        evidence: None,
    };
    let record_ref = reference(Domain::Record, &record).unwrap();
    let receipt = types::Receipt {
        contract: CONTRACT.into(),
        authority_id: r.authority_id.clone(),
        request_id: r.request_id.clone(),
        request_sha256: reference(Domain::Request, &r).unwrap().sha256,
        revision: 1,
        outcome: Outcome::Recorded,
        reason: None,
        record_ref: Some(record_ref.clone()),
    };
    schema::receipt(&receipt).unwrap();
    let stage = Frame {
        contract: CONTRACT.into(),
        authority_id: r.authority_id,
        revision: 1,
        previous_ref: None,
        phase: Phase::Stage,
        request_ref: reference(Domain::Request, &record.request).unwrap(),
        record: Some(record.clone()),
        receipt: Some(receipt.clone()),
        stage_ref: None,
        at_unix_ms: 10,
    };
    let stage_ref = reference(Domain::Frame, &stage).unwrap();
    assert_eq!(
        Frame::decode(&stage.canonical_bytes().unwrap()).unwrap(),
        stage
    );
    let confirm = Frame {
        contract: CONTRACT.into(),
        authority_id: stage.authority_id.clone(),
        revision: 2,
        previous_ref: Some(stage_ref.clone()),
        phase: Phase::Confirm,
        request_ref: stage.request_ref.clone(),
        record: None,
        receipt: None,
        stage_ref: Some(stage_ref),
        at_unix_ms: 10,
    };
    assert!(encode(&confirm).unwrap().len() < encode(&stage).unwrap().len());
    assert_eq!(
        Frame::decode(&confirm.canonical_bytes().unwrap()).unwrap(),
        confirm
    );
    assert_eq!(reference(Domain::Record, &record).unwrap(), record_ref);
    assert!(
        !serde_json::to_value(&record)
            .unwrap()
            .as_object()
            .unwrap()
            .contains_key("receipt")
    );
    assert_ne!(
        reference(Domain::Receipt, &receipt).unwrap().sha256,
        record_ref.sha256
    );
    for key in ["claim", "evidence"] {
        let mut value = serde_json::to_value(&record).unwrap();
        if key == "claim" {
            value["intent"].as_object_mut().unwrap().remove(key);
        } else {
            value.as_object_mut().unwrap().remove(key);
        }
        assert!(serde_json::from_value::<types::Record>(value).is_err());
    }
    assert_ne!(claim_ref, frozen);
}

#[test]
fn complete_report_hash_is_not_summary_raw_hash_and_renderer_never_truncates() {
    let original = prepared().report;
    let report = report::from_basis(original.basis.clone()).unwrap();
    assert_eq!(report, report::from_basis(report.basis.clone()).unwrap());
    assert_eq!(report.basis.rows.len(), 4);
    assert_ne!(
        c_hash(n::ReportingDomain::Report, &report).unwrap(),
        n::raw_sha256(report.summary_utf8.as_bytes())
    );
    let mut large = original.basis;
    for row in &mut large.rows {
        row.blockers = vec!["b".repeat(16384); 2];
    }
    large.validate().unwrap();
    assert_eq!(
        report::from_basis(large).unwrap_err().code(),
        "native_reporting_render_limit"
    );
}

#[test]
fn renderer_exact_64k_boundary_retains_every_row_and_refuses_64k_plus_one() {
    let mut basis = prepared().report.basis;
    for row in &mut basis.rows {
        row.blockers = vec![String::new()];
    }
    let initial = report::from_basis(basis.clone())
        .unwrap()
        .summary_utf8
        .len();
    let mut remaining = 65536 - initial;
    for row in &mut basis.rows {
        let take = remaining.min(16384);
        row.blockers[0] = "x".repeat(take);
        remaining -= take;
    }
    assert_eq!(remaining, 0);
    let full = report::from_basis(basis.clone()).unwrap();
    assert_eq!(full.summary_utf8.len(), 65536);
    assert_eq!(full.basis.rows.len(), 4);
    basis.rows.last_mut().unwrap().blockers[0].push('x');
    assert_eq!(
        report::from_basis(basis).unwrap_err().code(),
        "native_reporting_render_limit"
    );
}
