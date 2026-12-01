use super::*;
use super::{codec::*, model::LOCAL};
use crate::{
    ledger,
    storage::{self, Delivery, WorkspaceGuard},
    tasks,
};
use serde_json::{Value, json};
use std::{fs, path::Path, time::Duration};

mod review_02;
mod review_03;

const FIXTURE: &[u8] = include_bytes!("pilot-contract-v1-vectors.json");
const FIXTURE_SHA: &str = "e009ffd209bdeebe6111f47e16f0e18903d8a582c448fd3c93b54ee9cac80e7e";
fn vectors() -> Value {
    decode(FIXTURE).unwrap()
}
fn chain() -> Value {
    vectors()["chain"].clone()
}
fn rf(id: &str) -> Value {
    json!({"id":id,"sha256":"a".repeat(64)})
}
fn local(key: &str, revision: usize, op: &str, payload: Value) -> Value {
    json!({"contract":LOCAL,"authority_id":"fixture-authority","request_id":key,"expected_revision":revision,"at_unix_ms":1003,"operation":op,"payload":payload})
}
fn raw(v: &Value) -> Vec<u8> {
    canonical(v).unwrap()
}
fn query(now: u64) -> Vec<u8> {
    raw(
        &json!({"contract":LOCAL,"authority_id":"fixture-authority","now_unix_ms":now,"max_age_ms":100,"planning":[]}),
    )
}
fn operator() -> LocalOperator {
    LocalOperator::new("owner").unwrap()
}

struct Fixture {
    dir: tempfile::TempDir,
    revision: usize,
}
impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        fs::write(
            dir.path().join("coven.json"),
            br#"{"name":"coordination-test","agents":["owner"]}"#,
        )
        .unwrap();
        fs::create_dir(dir.path().join("state")).unwrap();
        fs::write(dir.path().join("state/tasks.json"), b"[]").unwrap();
        let guard = WorkspaceGuard::acquire(dir.path(), Duration::ZERO).unwrap();
        let rev = tasks::capture_snapshot(dir.path())
            .unwrap()
            .revision()
            .to_owned();
        let imported = ledger::import_tasks(dir.path(), &rev, &guard).unwrap();
        assert_eq!(
            imported.durability(),
            ledger::ActivationDurability::Confirmed
        );
        let binding = json!({"workspace_id":imported.view().workspace_id(),"epoch_id":imported.view().epoch_id()});
        drop(guard);
        let mut f = Self { dir, revision: 0 };
        f.write("init", "initialize", binding);
        f
    }
    fn root(&self) -> &Path {
        self.dir.path()
    }
    fn write(&mut self, key: &str, op: &str, payload: Value) -> Value {
        let request = local(key, self.revision, op, payload);
        let report = apply(self.root(), &raw(&request), &operator()).unwrap();
        assert_eq!(report.delivery, Delivery::Committed);
        assert_eq!(report.receipt["outcome"], "recorded", "{}", report.receipt);
        self.revision += 1;
        request
    }
    fn reject(&mut self, key: &str, op: &str, payload: Value, reason: &str) -> Value {
        let request = local(key, self.revision, op, payload);
        let report = apply(self.root(), &raw(&request), &operator()).unwrap();
        assert_eq!(report.receipt["outcome"], "rejected");
        assert_eq!(report.receipt["reason"], reason);
        self.revision += 1;
        request
    }
    fn run(&mut self, required: Value) {
        self.write("run","create_run",json!({"run_id":"fixture-run","owner":"owner","epic_ref":rf("epic"),"planning_ref":rf("planning"),"composer_assignment_id":"fixture-compose","required_contributions":required,"freshness_ms":100}));
    }
    fn assign(&mut self, key: &str, purpose: &str) {
        let c = chain();
        let p = &c["admit_request"]["payload"];
        self.write(&format!("assign-{key}"),"assign",json!({"run_id":"fixture-run","assignment_id":key,"purpose":purpose,"owner":"owner","ticket_ref":rf(key),"ticket_revision":1,"scope_ref":{"id":"scope","sha256":structured_hash("policy",&p["policy"]).unwrap()},"context_ref":{"id":"context","sha256":p["context_sha256"]},"inputs_ref":{"id":"inputs","sha256":p["inputs_sha256"]}}));
    }
    fn begin(&mut self) {
        self.write("attempt","begin_attempt",json!({"assignment_id":"fixture-compose","attempt_id":"fixture-compose-1","previous_attempt_id":null}));
    }
    fn record(&mut self, op: &str) {
        let c = chain();
        let (key, request, receipt) = match op {
            "record_reservation" => ("reserve", "reserve_request", "reserve_receipt"),
            "record_admission" => ("admit", "admit_request", "admit_receipt"),
            _ => ("cancel", "cancel_request", "cancel_receipt"),
        };
        self.write(key,op,json!({"assignment_id":"fixture-compose","attempt_id":"fixture-compose-1","request":c[request],"receipt":c[receipt]}));
    }
    fn prepared(required: Value) -> Self {
        let mut f = Self::new();
        f.run(required);
        f.assign("fixture-compose", "compose");
        f.begin();
        f.record("record_reservation");
        f
    }
    fn complete(&mut self) {
        self.record("record_admission");
        let c = chain();
        self.write("running","record_observation",json!({"assignment_id":"fixture-compose","attempt_id":"fixture-compose-1","observation":c["lookup_running"]["current"]}));
        self.record("record_cancel");
        self.write("result","record_result",json!({"assignment_id":"fixture-compose","attempt_id":"fixture-compose-1","seal":c["result_seal"],"result_utf8":"Fixture finding.\n","transcript_utf8":"{\"event\":1,\"type\":\"start\"}\n{\"event\":2,\"type\":\"finish\"}\n"}));
        self.write("completed","record_observation",json!({"assignment_id":"fixture-compose","attempt_id":"fixture-compose-1","observation":c["lookup_completed"]["current"]}));
    }
}

#[test]
fn guarded_progress_matches_public_view_and_rejects_foreign_guard() {
    let fixture = Fixture::prepared(json!([]));
    let other = Fixture::new();
    let expected = progress(fixture.root(), &query(1003)).unwrap();
    let guard = WorkspaceGuard::existing(fixture.root(), Duration::ZERO).unwrap();
    assert_eq!(
        progress_with_guard(fixture.root(), &query(1003), &guard).unwrap(),
        expected
    );
    assert_eq!(
        progress_with_guard(other.root(), &query(1003), &guard)
            .unwrap_err()
            .code(),
        "invalid_workspace_lock_owner"
    );
}

#[test]
fn common_exact_fixture_codec_bytes_and_materialized_chain() {
    assert_eq!(bytes_hash(FIXTURE), FIXTURE_SHA);
    let v = vectors();
    super::codec::fields(
        &v,
        "schema_version contract evidence_class positive raw_bytes reject chain semantic_vectors",
    )
    .unwrap();
    assert_eq!(v["schema_version"], 1);
    assert_eq!(v["contract"], CONTRACT);
    assert_eq!(v["evidence_class"], "conformance_fixture");
    assert_eq!(v["semantic_vectors"].as_array().unwrap().len(), 21);
    super::codec::fields(&v["chain"], "reserve_request reserve_receipt reservation_ref admit_request admit_receipt admission_ref lookup_running cancel_request cancel_receipt cancellation_ref result_seal seal_ref lookup_completed").unwrap();
    assert_eq!(v["positive"].as_array().unwrap().len(), 7);
    assert_eq!(v["raw_bytes"].as_array().unwrap().len(), 4);
    assert_eq!(v["reject"].as_array().unwrap().len(), 9);
    for row in v["positive"].as_array().unwrap() {
        let parsed = decode(row["input_utf8"].as_str().unwrap().as_bytes()).unwrap();
        assert_eq!(
            String::from_utf8(canonical(&parsed).unwrap()).unwrap(),
            row["canonical_utf8"]
        );
        assert_eq!(
            structured_hash(row["kind"].as_str().unwrap(), &parsed).unwrap(),
            row["sha256"]
        );
        match row["kind"].as_str().unwrap() {
            "reserve" | "admit" => wire::request(&parsed).unwrap(),
            "policy" => wire::policy(&parsed).unwrap(),
            "receipt" => wire::receipt(&parsed).unwrap(),
            "inputs" => wire::inputs(
                &parsed,
                row.get("policy_read_roots")
                    .unwrap_or(&json!(["/fixture/read"])),
            )
            .unwrap(),
            _ => {}
        }
    }
    for row in v["raw_bytes"].as_array().unwrap() {
        let b = row["utf8"].as_str().unwrap().as_bytes();
        assert_eq!(b.len(), row["bytes"].as_u64().unwrap() as usize);
        assert_eq!(bytes_hash(b), row["sha256"]);
    }
    for row in v["reject"].as_array().unwrap() {
        assert!(
            decode(row["input_utf8"].as_str().unwrap().as_bytes()).is_err(),
            "{}",
            row["id"]
        );
    }
    let c = &v["chain"];
    for prefix in ["reserve", "admit", "cancel"] {
        wire::pair(
            &c[format!("{prefix}_request")],
            &c[format!("{prefix}_receipt")],
        )
        .unwrap();
    }
    for (receipt, reference) in [
        ("reserve_receipt", "reservation_ref"),
        ("admit_receipt", "admission_ref"),
        ("cancel_receipt", "cancellation_ref"),
    ] {
        assert_eq!(wire::receipt_ref(&c[receipt]).unwrap(), c[reference]);
    }
    assert_eq!(wire::seal_ref(&c["result_seal"]).unwrap(), c["seal_ref"]);
    wire::lookup(&c["lookup_running"], None).unwrap();
    wire::lookup(&c["lookup_completed"], Some(&c["result_seal"])).unwrap();
    assert_eq!(
        c["cancel_receipt"]["facts"]["local_termination"],
        "not_observed"
    );
    assert_eq!(c["result_seal"]["terminal_cause"], "completed");
}

#[test]
fn manifest_policy_order_aliases_limits_and_empty_tools() {
    let v = vectors();
    let row = &v["positive"][6];
    let roots = &row["policy_read_roots"];
    let input = decode(row["input_utf8"].as_str().unwrap().as_bytes()).unwrap();
    for permutation in [
        vec![3, 2, 1, 0],
        vec![0, 1, 3, 2],
        vec![1, 0, 2, 3],
        vec![0, 0, 2, 3],
    ] {
        let bad = json!({"files":permutation.iter().map(|&i|input["files"][i].clone()).collect::<Vec<_>>()});
        assert!(wire::inputs(&bad, roots).is_err());
    }
    for path in [
        "/A.md",
        "./A.md",
        "x/../A.md",
        "x/./A.md",
        "",
        "x//A.md",
        "x/",
        "x\\A.md",
        "x\0A.md",
        "x\u{7f}A.md",
        "x\u{85}A.md",
    ] {
        let mut bad = input.clone();
        bad["files"][0]["path"] = json!(path);
        assert!(wire::inputs(&bad, roots).is_err());
    }
    let mut bad = input.clone();
    bad["files"][0]["root_index"] = json!(11);
    assert!(wire::inputs(&bad, roots).is_err());
    for roots in [
        json!([]),
        json!(["/"]),
        json!(["relative"]),
        json!(["/fixture/read/"]),
        json!(["/fixture//read"]),
        json!(["/fixture/./read"]),
        json!(["/fixture/../read"]),
        json!(["/fixture\\read"]),
        json!(["/fixture/\u{1}read"]),
        json!(["/fixture/b", "/fixture/a"]),
        json!(["/fixture/read", "/fixture/read"]),
        json!((0..17).map(|i| format!("/root{i:02}")).collect::<Vec<_>>()),
    ] {
        assert!(wire::roots(&roots).is_err());
    }
    let mut p = chain()["admit_request"]["payload"]["policy"].clone();
    p["tools"] = json!([]);
    wire::policy(&p).unwrap();
    assert_eq!(p["tools"], json!([]));
    for field in [
        "shell",
        "worker_network",
        "child_execution",
        "inherited_grants",
        "permission_escalation",
    ] {
        let mut bad = p.clone();
        bad[field] = json!("allow");
        assert!(wire::policy(&bad).is_err());
    }
    p["limits"]["tool_rounds"] = json!(9);
    assert!(wire::policy(&p).is_err());
}

#[test]
fn closed_schemas_and_untrusted_result_cannot_mint_decisions() {
    let mut f = Fixture::prepared(json!([]));
    let before = fs::read_dir(f.root().join("state/coordination-v1"))
        .unwrap()
        .count();
    for field in [
        "human_acceptance",
        "verification",
        "grant",
        "evidence_class",
        "native_qualified",
    ] {
        let mut p = json!({"assignment_id":"fixture-compose","attempt_id":"fixture-compose-1","result_ref":rf("claim"),"summary":"worker says success"});
        p[field] = json!("accepted");
        let r = local("worker", f.revision, "worker_result", p);
        assert!(apply(f.root(), &raw(&r), &operator()).is_err());
    }
    assert_eq!(
        fs::read_dir(f.root().join("state/coordination-v1"))
            .unwrap()
            .count(),
        before
    );
    f.write("worker","worker_result",json!({"assignment_id":"fixture-compose","attempt_id":"fixture-compose-1","result_ref":rf("claim"),"summary":"worker says success"}));
    let view = progress(f.root(), &query(1003)).unwrap();
    assert!(view["assignments"][0]["candidate"].is_null());
    assert_eq!(view["assignments"][0]["decisions"], json!([]));
    assert_eq!(view["dispatch_eligible"], false);
    let mut r = chain()["reserve_request"].clone();
    r["payload"]["context_utf8"] = json!("not allowed");
    assert!(wire::request(&r).is_err());
    r = chain()["admit_request"].clone();
    r["payload"]
        .as_object_mut()
        .unwrap()
        .remove("authorization_ref");
    assert!(wire::request(&r).is_err());
    let mut seal = chain()["result_seal"].clone();
    seal["semantic_acceptance"] = json!("accepted");
    assert!(wire::seal(&seal).is_err());
}

#[test]
fn receipt_observation_and_read_nullability_matrix() {
    let c = chain();
    let conflict = json!({"contract":CONTRACT,"operation":"admit","caller":c["admit_request"]["caller"],"request_id":c["admit_request"]["request_id"],"request_sha256":"b".repeat(64),"outcome":"conflict","reason":"changed binding","prior_receipt_ref":c["admission_ref"]});
    wire::conflict(&conflict).unwrap();
    assert!(wire::receipt(&conflict).is_err());
    let rejected = json!({"contract":CONTRACT,"operation":"admit","caller":c["admit_request"]["caller"],"request_id":"reject","request_sha256":"a".repeat(64),"outcome":"rejected","reason":"denied","authority_revision":2,"facts":{"execution_authorized":false,"execution_id":null,"reservation_ref":null}});
    wire::receipt(&rejected).unwrap();
    for (field, value) in [
        ("execution_authorized", json!(true)),
        ("execution_id", json!("invented")),
    ] {
        let mut r = rejected.clone();
        r["facts"][field] = value;
        assert!(wire::receipt(&r).is_err());
    }
    let mut r = rejected.clone();
    r["facts"]
        .as_object_mut()
        .unwrap()
        .remove("reservation_ref");
    assert!(wire::receipt(&r).is_err());
    r = rejected.clone();
    r["reason"] = json!("");
    assert!(wire::receipt(&r).is_err());
    for (field, value) in [
        ("state", json!("reserved")),
        ("execution_id", Value::Null),
        ("terminal_cause", json!("completed")),
        ("local_termination", json!("observed_no_execution")),
    ] {
        let mut o = c["lookup_running"]["current"].clone();
        o[field] = value;
        assert!(wire::observation(&o, None).is_err());
    }
    let mut o = c["lookup_completed"]["current"].clone();
    o["result_ref"] = Value::Null;
    assert!(wire::observation(&o, Some(&c["result_seal"])).is_err());
    assert!(wire::observation(&c["lookup_completed"]["current"], None).is_err());
    let mut l = c["lookup_running"].clone();
    l["outcome"] = json!("not_found");
    assert!(wire::lookup(&l, None).is_err());
    l = c["lookup_running"].clone();
    l["receipt_ref"] = Value::Null;
    assert!(wire::lookup(&l, None).is_err());
    let selector = json!({"contract":CONTRACT,"caller":c["result_seal"]["caller"],"reservation_ref":c["reservation_ref"]});
    let inspect = json!({"contract":CONTRACT,"selector":selector,"outcome":"found","observation":c["lookup_running"]["current"]});
    wire::read_response(&inspect, false, None).unwrap();
    let mut bad = inspect.clone();
    bad["outcome"] = json!("not_found");
    assert!(wire::read_response(&bad, false, None).is_err());
    let result = json!({"contract":CONTRACT,"selector":selector,"outcome":"available","observation":c["lookup_completed"]["current"],"seal_ref":c["seal_ref"],"seal":c["result_seal"]});
    wire::read_response(&result, true, Some(&c["result_seal"])).unwrap();
    for field in ["observation", "seal_ref"] {
        let mut bad = result.clone();
        bad[field] = Value::Null;
        assert!(wire::read_response(&bad, true, Some(&c["result_seal"])).is_err());
    }
    let mut bad = result.clone();
    bad["outcome"] = json!("not_available");
    assert!(wire::read_response(&bad, true, Some(&c["result_seal"])).is_err());
}

#[test]
fn durable_restart_replay_cas_conflict_and_frozen_rejection() {
    let mut f = Fixture::prepared(json!([]));
    let request=f.reject("retry","begin_attempt",json!({"assignment_id":"fixture-compose","attempt_id":"second","previous_attempt_id":"fixture-compose-1"}),"coordination_reconcile_before_retry");
    let report = apply(f.root(), &raw(&request), &operator()).unwrap();
    assert_eq!(report.receipt["outcome"], "rejected");
    let mut changed = request.clone();
    changed["request_id"] = json!("stale");
    assert_eq!(
        apply(f.root(), &raw(&changed), &operator())
            .err()
            .unwrap()
            .code(),
        "coordination_revision_conflict"
    );
    changed = request.clone();
    changed["payload"]["attempt_id"] = json!("changed");
    assert_eq!(
        apply(f.root(), &raw(&changed), &operator())
            .err()
            .unwrap()
            .code(),
        "coordination_request_binding_conflict"
    );
    let l = lookup(
        f.root(),
        &raw(&json!({"contract":LOCAL,"authority_id":"fixture-authority","request_id":"retry"})),
    )
    .unwrap();
    assert_eq!(l["receipt"], report.receipt);
    f.write("unknown","mark_unknown",json!({"assignment_id":"fixture-compose","attempt_id":"fixture-compose-1","reason":"lost ACK; lookup original reserve key"}));
    let view = progress(f.root(), &query(1003)).unwrap();
    assert_eq!(view["assignments"][0]["operational_phase"], "unknown");
    assert_eq!(view["dispatch_eligible"], false);
    f.reject("blind-retry","begin_attempt",json!({"assignment_id":"fixture-compose","attempt_id":"second","previous_attempt_id":"fixture-compose-1"}),"coordination_reconcile_before_retry");
}

#[test]
fn concurrent_cas_and_same_key_binding_are_serialized() {
    let f = Fixture::prepared(json!([]));
    let root = f.root().to_owned();
    let rev = f.revision;
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(3));
    let mut handles = Vec::new();
    for index in 0..2 {
        let root = root.clone();
        let barrier = barrier.clone();
        handles.push(std::thread::spawn(move || { let r=local("concurrent",rev,"mark_unknown",json!({"assignment_id":"fixture-compose","attempt_id":"fixture-compose-1","reason":format!("lost-{index}")}));barrier.wait();apply(&root,&raw(&r),&operator()) }));
    }
    barrier.wait();
    let results: Vec<_> = handles.into_iter().map(|h| h.join().unwrap()).collect();
    assert_eq!(results.iter().filter(|r| r.is_ok()).count(), 1);
    assert_eq!(
        results
            .iter()
            .filter(|r| r
                .as_ref()
                .is_err_and(|e| e.code() == "coordination_request_binding_conflict"))
            .count(),
        1
    );
    let root = f.root().to_owned();
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(3));
    let mut handles = Vec::new();
    for index in 0..2 {
        let root = root.clone();
        let barrier = barrier.clone();
        handles.push(std::thread::spawn(move || {let r=local(&format!("distinct-{index}"),rev+1,"mark_unknown",json!({"assignment_id":"fixture-compose","attempt_id":"fixture-compose-1","reason":"still unknown"}));barrier.wait();apply(&root,&raw(&r),&operator())}));
    }
    barrier.wait();
    let results: Vec<_> = handles.into_iter().map(|h| h.join().unwrap()).collect();
    assert_eq!(results.iter().filter(|r| r.is_ok()).count(), 1);
    assert_eq!(
        results
            .iter()
            .filter(|r| r
                .as_ref()
                .is_err_and(|e| e.code() == "coordination_revision_conflict"))
            .count(),
        1
    );
}

#[test]
fn no_effect_reads_missing_authority_corruption_and_foreign_binding() {
    let dir = tempfile::tempdir().unwrap();
    assert!(progress(dir.path(), &query(1003)).is_err());
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
    let f = Fixture::prepared(json!([]));
    let before = snapshot(f.root());
    progress(f.root(), &query(1003)).unwrap();
    lookup(
        f.root(),
        &raw(&json!({"contract":LOCAL,"authority_id":"fixture-authority","request_id":"absent"})),
    )
    .unwrap();
    assert_eq!(snapshot(f.root()), before);
    let path = f.root().join("state/coordination-v1/000002.json");
    let original = fs::read(&path).unwrap();
    fs::write(&path, b"{}").unwrap();
    assert!(progress(f.root(), &query(1003)).is_err());
    fs::write(&path, &original).unwrap();
    fs::remove_file(&path).unwrap();
    assert_eq!(
        progress(f.root(), &query(1003)).err().unwrap().code(),
        "coordination_authority_corrupt_or_unsupported"
    );
    fs::write(&path, &original).unwrap();
    let mut q: Value = serde_json::from_slice(&query(1003)).unwrap();
    q["authority_id"] = json!("foreign");
    assert!(progress(f.root(), &raw(&q)).is_err());
    let other = Fixture::new();
    let guard = WorkspaceGuard::existing(other.root(), Duration::ZERO).unwrap();
    drop(guard);
    // A complete valid journal transplanted into a different epoch still rejects.
    let target = other.root().join("state/coordination-v1/000001.json");
    fs::write(
        target,
        fs::read(f.root().join("state/coordination-v1/000001.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(
        progress(other.root(), &query(1003)).err().unwrap().code(),
        "coordination_authority_binding_changed"
    );
}
fn snapshot(root: &Path) -> Vec<(String, Vec<u8>)> {
    fn walk(root: &Path, path: &Path, out: &mut Vec<(String, Vec<u8>)>) {
        for e in fs::read_dir(path).unwrap() {
            let e = e.unwrap();
            if e.file_type().unwrap().is_dir() {
                walk(root, &e.path(), out)
            } else {
                out.push((
                    e.path()
                        .strip_prefix(root)
                        .unwrap()
                        .to_string_lossy()
                        .into_owned(),
                    fs::read(e.path()).unwrap(),
                ));
            }
        }
    }
    let mut out = Vec::new();
    walk(root, root, &mut out);
    out.sort();
    out
}

struct Denied;
impl TrustedLocalCaller for Denied {
    fn identity(&self) -> &str {
        "untrusted"
    }
    fn authorize(&self, _: &Value) -> crate::Result<()> {
        Err(crate::Error("test_caller_denied"))
    }
}
#[test]
fn authorization_is_injected_before_effects_not_an_actor_string() {
    let f = Fixture::prepared(json!(["child"]));
    let before = snapshot(f.root());
    let r = local(
        "deny",
        f.revision,
        "exclude",
        json!({"run_id":"fixture-run","assignment_id":"child","reason":"operator choice"}),
    );
    assert!(apply(f.root(), &raw(&r), &Denied).is_err());
    assert_eq!(snapshot(f.root()), before);
    let report = apply(
        f.root(),
        &raw(&r),
        &LocalOperator::new("not-owner").unwrap(),
    )
    .unwrap();
    assert_eq!(
        report.receipt["reason"],
        "coordination_exclusion_owner_or_scope"
    );
}

struct Uncertain {
    calls: std::cell::Cell<usize>,
}
impl storage::EvidenceIo for Uncertain {
    fn sync_dir(&self, path: &Path) -> std::io::Result<()> {
        let n = self.calls.get();
        self.calls.set(n + 1);
        // prepare_directory's two syncs succeed; subsequent confirmation/publication
        // sync fails. Tests initialize a fresh authority to hit publication itself.
        if n >= 2 {
            Err(std::io::Error::other("injected sync loss"))
        } else {
            crate::platform::sync_directory(path)
        }
    }
}
#[test]
fn durability_uncertainty_is_not_success_and_reads_do_not_confirm() {
    let f = Fixture::new();
    let r = local(
        "uncertain",
        f.revision,
        "create_run",
        json!({"run_id":"fixture-run","owner":"owner","epic_ref":rf("epic"),"planning_ref":rf("planning"),"composer_assignment_id":"fixture-compose","required_contributions":[],"freshness_ms":100}),
    );
    // Fail the publication directory sync, after two prepare syncs and one
    // prefix confirmation sync, preserving the actually published successor.
    struct PublishUncertain(std::cell::Cell<usize>);
    impl storage::EvidenceIo for PublishUncertain {
        fn sync_dir(&self, p: &Path) -> std::io::Result<()> {
            let n = self.0.get();
            self.0.set(n + 1);
            if n == 3 {
                Err(std::io::Error::other("lost ACK"))
            } else {
                crate::platform::sync_directory(p)
            }
        }
    }
    let report = super::authority::apply_test_io(
        f.root(),
        &raw(&r),
        &operator(),
        &PublishUncertain(std::cell::Cell::new(0)),
    )
    .unwrap();
    assert_eq!(report.delivery, Delivery::DurabilityUncertain);
    let before = snapshot(f.root());
    assert_eq!(progress(f.root(), &query(1003)).unwrap()["revision"], 2);
    assert_eq!(snapshot(f.root()), before);
    let replay = apply(f.root(), &raw(&r), &operator()).unwrap();
    assert_eq!(replay.receipt, report.receipt);
    assert_eq!(replay.delivery, Delivery::Committed);
    let pending = local("pending", 2, "assign", json!({}));
    assert!(apply(f.root(), &raw(&pending), &operator()).is_err());
    let uncertain = super::authority::apply_test_io(
        f.root(),
        &raw(&r),
        &operator(),
        &Uncertain {
            calls: std::cell::Cell::new(2),
        },
    )
    .unwrap();
    assert_eq!(uncertain.delivery, Delivery::DurabilityUncertain);
}

#[test]
fn composer_reservation_required_manifest_exclusion_and_no_native_promotion() {
    let mut f = Fixture::new();
    f.run(json!(["child"]));
    f.assign("child", "contribute");
    f.reject(
        "too-soon",
        "begin_attempt",
        json!({"assignment_id":"child","attempt_id":"child-1","previous_attempt_id":null}),
        "coordination_reserve_composer_before_fanout",
    );
    f.assign("fixture-compose", "compose");
    f.begin();
    f.record("record_reservation");
    f.write(
        "child-start",
        "begin_attempt",
        json!({"assignment_id":"child","attempt_id":"child-1","previous_attempt_id":null}),
    );
    let c = chain();
    f.reject("blocked-admit","record_admission",json!({"assignment_id":"fixture-compose","attempt_id":"fixture-compose-1","request":c["admit_request"],"receipt":c["admit_receipt"]}),"coordination_composition_blocked");
    let view = progress(f.root(), &query(1003)).unwrap();
    assert_eq!(view["runs"][0]["structural_composition_eligible"], false);
    f.write(
        "exclude",
        "exclude",
        json!({"run_id":"fixture-run","assignment_id":"child","reason":"explicit scope reduction"}),
    );
    let view = progress(f.root(), &query(1003)).unwrap();
    assert_eq!(view["runs"][0]["structural_composition_eligible"], true);
    assert_eq!(
        view["runs"][0]["unchanged_parent_criteria_satisfied"],
        false
    );
    assert_eq!(view["runs"][0]["dispatch_eligible"], false);
    f.complete();
    let view = progress(f.root(), &query(1003)).unwrap();
    assert_eq!(
        view["assignments"][1]["observation"]["terminal_cause"],
        "completed"
    );
    assert_eq!(view["native_qualified"], false);
}

#[test]
fn result_binding_decisions_freshness_planning_and_rework_invalidation() {
    let mut f = Fixture::prepared(json!([]));
    f.complete();
    let c = chain();
    let decision = json!({"assignment_id":"fixture-compose","assignment_revision":1,"result_ref":c["seal_ref"],"decision":"accept","evidence_ref":rf("human")});
    f.reject(
        "premature-human",
        "human_decision",
        decision.clone(),
        "coordination_verification_required",
    );
    let mut verify = decision.clone();
    verify["decision"] = json!("pass");
    f.write("verify", "verify", verify);
    f.write("human", "human_decision", decision);
    let mut q: Value = serde_json::from_slice(&query(1003)).unwrap();
    q["planning"] = json!([{"ticket_ref":rf("fixture-compose"),"status":"in-progress"}]);
    let view = progress(f.root(), &raw(&q)).unwrap();
    assert_eq!(
        view["assignments"][0]["planned_ticket_status"],
        "in-progress"
    );
    assert_eq!(
        view["assignments"][0]["operational_phase"],
        "review_blocked"
    );
    assert_eq!(view["assignments"][0]["accepted_native_result"], false);
    assert_eq!(
        view["assignments"][0]["decisions"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(
        progress(f.root(), &query(2000)).unwrap()["assignments"][0]["freshness"],
        "stale"
    );
    let mut revise = json!({"assignment_id":"fixture-compose","ticket_ref":rf("fixture-compose"),"ticket_revision":2,"scope_ref":rf("scope"),"context_ref":rf("new-context"),"inputs_ref":rf("new-inputs")});
    f.write("revise", "revise", revise.take());
    let view = progress(f.root(), &query(1003)).unwrap();
    assert!(view["assignments"][0]["candidate"].is_null());
    assert_eq!(view["assignments"][0]["decisions"], json!([]));
    assert_eq!(view["assignments"][0]["operational_phase"], "stale_inputs");
    f.write("linked-retry","begin_attempt",json!({"assignment_id":"fixture-compose","attempt_id":"fixture-compose-2","previous_attempt_id":"fixture-compose-1"}));
    let view = progress(f.root(), &query(1003)).unwrap();
    assert_eq!(
        view["assignments"][0]["previous_attempt_id"],
        "fixture-compose-1"
    );
}

#[test]
fn foreign_and_tampered_seals_cannot_supply_results() {
    let mut f = Fixture::prepared(json!([]));
    f.record("record_admission");
    let c = chain();
    let payload = json!({"assignment_id":"fixture-compose","attempt_id":"fixture-compose-1","seal":c["result_seal"],"result_utf8":"Fixture finding.\n","transcript_utf8":"{\"event\":1,\"type\":\"start\"}\n{\"event\":2,\"type\":\"finish\"}\n"});
    for (index, field) in ["caller", "request_sha256", "policy_sha256", "admission_ref"]
        .iter()
        .enumerate()
    {
        let mut p = payload.clone();
        match *field {
            "caller" => p["seal"][field]["attempt_id"] = json!("foreign"),
            "admission_ref" => p["seal"][field] = rf("foreign"),
            _ => p["seal"][field] = json!("b".repeat(64)),
        };
        let r = local(&format!("foreign-{index}"), f.revision, "record_result", p);
        let report = apply(f.root(), &raw(&r), &operator()).unwrap();
        assert_eq!(report.receipt["outcome"], "rejected");
        f.revision += 1;
    }
    for field in ["result_utf8", "transcript_utf8"] {
        let mut p = payload.clone();
        p[field] = json!("tampered");
        let before = snapshot(f.root());
        assert!(
            apply(
                f.root(),
                &raw(&local("tampered", f.revision, "record_result", p)),
                &operator()
            )
            .is_err()
        );
        assert_eq!(snapshot(f.root()), before);
    }
    let mut p = payload.clone();
    p["seal"]["result"]["path"] = json!("/untrusted/path");
    assert!(
        apply(
            f.root(),
            &raw(&local("path", f.revision, "record_result", p)),
            &operator()
        )
        .is_err()
    );
}

/// Explicit controlled fixture producers, not regeneration of common goldens.
/// Rebind the published chain to an independent contribution and recompute its
/// internal refs; the common fixture itself remains byte-identical and pinned.
fn contribution_chain(key: &str, attempt: &str) -> Value {
    let mut c = chain();
    let caller = json!({"authority_id":"fixture-authority","run_id":"fixture-run","assignment_id":key,"attempt_id":attempt});
    let session = json!(format!("worker-session-{attempt}"));
    let task = json!(format!("worker-task-{attempt}"));
    let execution = json!(format!("execution-{attempt}"));
    c["reserve_request"]["caller"] = caller.clone();
    c["reserve_request"]["payload"]["purpose"] = json!("contribute");
    c["reserve_receipt"]["caller"] = caller.clone();
    c["reserve_receipt"]["request_sha256"] =
        json!(structured_hash("reserve", &c["reserve_request"]).unwrap());
    c["reserve_receipt"]["facts"]["reservation_id"] = json!(format!("reservation-{attempt}"));
    c["reserve_receipt"]["facts"]["native_session_id"] = session.clone();
    c["reserve_receipt"]["facts"]["native_task_id"] = task.clone();
    c["reservation_ref"] = wire::receipt_ref(&c["reserve_receipt"]).unwrap();
    c["admit_request"]["caller"] = caller.clone();
    c["admit_request"]["payload"]["reservation_ref"] = c["reservation_ref"].clone();
    c["admit_receipt"]["caller"] = caller.clone();
    c["admit_receipt"]["facts"]["reservation_ref"] = c["reservation_ref"].clone();
    c["admit_receipt"]["facts"]["native_session_id"] = session.clone();
    c["admit_receipt"]["facts"]["native_task_id"] = task.clone();
    c["admit_receipt"]["facts"]["execution_id"] = execution.clone();
    c["admit_receipt"]["request_sha256"] =
        json!(structured_hash("admit", &c["admit_request"]).unwrap());
    c["admission_ref"] = wire::receipt_ref(&c["admit_receipt"]).unwrap();
    for k in ["caller", "reservation_ref", "admission_ref"] {
        c["result_seal"][k] = if k == "caller" {
            caller.clone()
        } else {
            c[k].clone()
        };
    }
    c["result_seal"]["native_session_id"] = session.clone();
    c["result_seal"]["native_task_id"] = task.clone();
    c["result_seal"]["execution_id"] = execution.clone();
    c["result_seal"]["request_sha256"] = c["admit_receipt"]["request_sha256"].clone();
    c["result_seal"]["result"]["id"] = json!(format!("result-{attempt}"));
    c["result_seal"]["transcript"]["id"] = json!(format!("transcript-{attempt}"));
    c["seal_ref"] = wire::seal_ref(&c["result_seal"]).unwrap();
    let mut o = c["lookup_completed"]["current"].clone();
    for k in [
        "caller",
        "reservation_ref",
        "admission_ref",
        "native_session_id",
        "native_task_id",
        "execution_id",
    ] {
        o[k] = c["result_seal"][k].clone();
    }
    o["cancellation_ref"] = Value::Null;
    o["result_ref"] = c["seal_ref"].clone();
    c["observation"] = o;
    wire::pair(&c["reserve_request"], &c["reserve_receipt"]).unwrap();
    wire::pair(&c["admit_request"], &c["admit_receipt"]).unwrap();
    c
}
fn complete_contribution(f: &mut Fixture, key: &str) -> Value {
    let attempt = format!("{key}-1");
    let c = contribution_chain(key, &attempt);
    f.write(
        &format!("begin-{key}"),
        "begin_attempt",
        json!({"assignment_id":key,"attempt_id":attempt,"previous_attempt_id":null}),
    );
    for (local, wire) in [
        ("record_reservation", "reserve"),
        ("record_admission", "admit"),
    ] {
        f.write(&format!("{local}-{key}"),local,json!({"assignment_id":key,"attempt_id":attempt,"request":c[format!("{wire}_request")],"receipt":c[format!("{wire}_receipt")]}));
    }
    f.write(&format!("result-{key}"),"record_result",json!({"assignment_id":key,"attempt_id":attempt,"seal":c["result_seal"],"result_utf8":"Fixture finding.\n","transcript_utf8":"{\"event\":1,\"type\":\"start\"}\n{\"event\":2,\"type\":\"finish\"}\n"}));
    f.write(
        &format!("observation-{key}"),
        "record_observation",
        json!({"assignment_id":key,"attempt_id":attempt,"observation":c["observation"]}),
    );
    f.write(&format!("consume-{key}"),"consume",json!({"run_id":"fixture-run","assignment_id":key,"assignment_revision":1,"result_ref":c["seal_ref"]}));
    c
}

#[test]
fn accepted_sibling_inputs_survive_retry_and_stale_changed_rejected_inputs_block() {
    let mut f = Fixture::prepared(json!(["child-a", "child-b"]));
    f.assign("child-a", "contribute");
    f.assign("child-b", "contribute");
    let a = complete_contribution(&mut f, "child-a");
    let before =
        progress(f.root(), &query(1003)).unwrap()["runs"][0]["consumption"]["child-a"].clone();
    assert_eq!(
        progress(f.root(), &query(1003)).unwrap()["runs"][0]["structural_composition_eligible"],
        false
    );
    let b = complete_contribution(&mut f, "child-b");
    assert_eq!(
        progress(f.root(), &query(1003)).unwrap()["runs"][0]["structural_composition_eligible"],
        true
    );
    f.write("retry-child-b","begin_attempt",json!({"assignment_id":"child-b","attempt_id":"child-b-2","previous_attempt_id":"child-b-1"}));
    let view = progress(f.root(), &query(1003)).unwrap();
    assert_eq!(view["runs"][0]["consumption"]["child-a"], before);
    assert_eq!(view["runs"][0]["structural_composition_eligible"], false);
    // No accepted sibling bytes/selection are cleared when a sibling is retried.
    assert_eq!(
        view["runs"][0]["consumption"]["child-b"]["result_ref"],
        b["seal_ref"]
    );
    f.write("exclude-b","exclude",json!({"run_id":"fixture-run","assignment_id":"child-b","reason":"explicit retry deferral"}));
    assert_eq!(
        progress(f.root(), &query(1003)).unwrap()["runs"][0]["structural_composition_eligible"],
        true
    );
    assert_eq!(
        progress(f.root(), &query(2000)).unwrap()["runs"][0]["structural_composition_eligible"],
        false
    );
    let review = json!({"assignment_id":"child-a","assignment_revision":1,"result_ref":a["seal_ref"],"decision":"fail","evidence_ref":rf("failed-check")});
    f.write("reject-a", "verify", review);
    assert_eq!(
        progress(f.root(), &query(1003)).unwrap()["runs"][0]["structural_composition_eligible"],
        false
    );
}

#[test]
fn changed_contribution_invalidates_composer_candidate_and_scoped_acceptance() {
    let mut f = Fixture::prepared(json!(["child"]));
    f.assign("child", "contribute");
    complete_contribution(&mut f, "child");
    f.complete();
    let view = progress(f.root(), &query(1003)).unwrap();
    let composer = view["assignments"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["assignment_id"] == "fixture-compose")
        .unwrap();
    assert!(!composer["candidate"].is_null());
    f.write("change-child","revise",json!({"assignment_id":"child","ticket_ref":rf("child-new"),"ticket_revision":2,"scope_ref":rf("scope"),"context_ref":rf("changed"),"inputs_ref":rf("inputs")}));
    let view = progress(f.root(), &query(1003)).unwrap();
    let composer = view["assignments"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["assignment_id"] == "fixture-compose")
        .unwrap();
    assert!(composer["candidate"].is_null());
    assert_eq!(composer["decisions"], json!([]));
    assert_eq!(view["runs"][0]["structural_composition_eligible"], false);
}

#[test]
fn byte_depth_unknown_version_and_cli_outcomes_are_bounded() {
    assert!(decode(&vec![b' '; MAX_BYTES + 1]).is_err());
    assert!(decode(format!("{}0{}", "[".repeat(17), "]".repeat(17)).as_bytes()).is_err());
    let f = Fixture::prepared(json!([]));
    let file = f.root().join("query.json");
    fs::write(&file, query(1003)).unwrap();
    let report = command("progress", f.root(), &file, None, false);
    assert_eq!(report.exit_code, 0);
    fs::write(
        &file,
        raw(&json!({"contract":LOCAL,"authority_id":"fixture-authority","request_id":"absent"})),
    )
    .unwrap();
    assert_eq!(command("lookup", f.root(), &file, None, false).exit_code, 2);
    assert_eq!(
        command("apply", f.root(), &file, Some("owner"), false).exit_code,
        1
    );
    let mut r = local(
        "unsupported",
        f.revision,
        "mark_unknown",
        json!({"assignment_id":"fixture-compose","attempt_id":"fixture-compose-1","reason":"unknown"}),
    );
    r["contract"] = json!("coven.coordination.v2");
    let before = snapshot(f.root());
    assert!(apply(f.root(), &raw(&r), &operator()).is_err());
    assert_eq!(snapshot(f.root()), before);
}

#[test]
fn reserved_composer_selection_evolves_but_admitted_inputs_and_operation_are_frozen() {
    let mut f = Fixture::prepared(json!([]));
    let c = chain();
    let prior =
        progress(f.root(), &query(1003)).unwrap()["assignments"][0]["reservation_ref"].clone();
    let context = "Final context selected after contributor fan-out.";
    f.write("select-final","revise",json!({"assignment_id":"fixture-compose","ticket_ref":rf("fixture-compose"),"ticket_revision":2,"scope_ref":{"id":"scope","sha256":c["admit_receipt"]["facts"]["policy_sha256"]},"context_ref":{"id":"final-context","sha256":bytes_hash(context.as_bytes())},"inputs_ref":{"id":"inputs","sha256":c["admit_request"]["payload"]["inputs_sha256"]}}));
    let mut request = c["admit_request"].clone();
    request["payload"]["assignment_revision"] = json!(2);
    request["payload"]["context_utf8"] = json!(context);
    request["payload"]["context_sha256"] = json!(bytes_hash(context.as_bytes()));
    let mut receipt = c["admit_receipt"].clone();
    receipt["facts"]["context_sha256"] = request["payload"]["context_sha256"].clone();
    receipt["request_sha256"] = json!(structured_hash("admit", &request).unwrap());
    f.write("final-admit","record_admission",json!({"assignment_id":"fixture-compose","attempt_id":"fixture-compose-1","request":request,"receipt":receipt}));
    let view = progress(f.root(), &query(1003)).unwrap();
    assert_eq!(view["assignments"][0]["reservation_ref"], prior);
    assert_eq!(view["assignments"][0]["assignment_revision"], 2);
    assert_eq!(
        view["assignments"][0]["capsule_operations"]["admit"]["request_id"],
        "fixture-admit-1"
    );
    for key in ["fixture-admit-1", "replacement-id"] {
        let mut changed = request.clone();
        changed["request_id"] = json!(key);
        changed["payload"]["context_utf8"] = json!("changed after admission");
        changed["payload"]["context_sha256"] = json!(bytes_hash(b"changed after admission"));
        let mut rec = receipt.clone();
        rec["request_id"] = json!(key);
        rec["facts"]["context_sha256"] = changed["payload"]["context_sha256"].clone();
        rec["request_sha256"] = json!(structured_hash("admit", &changed).unwrap());
        f.reject(&format!("conflict-{key}"),"record_admission",json!({"assignment_id":"fixture-compose","attempt_id":"fixture-compose-1","request":changed,"receipt":rec}),"coordination_attempt_binding_conflict");
    }
    let declaration = view["assignments"][0]["declaration"].clone();
    let mut revised = declaration;
    for k in ["run_id", "purpose", "owner"] {
        revised.as_object_mut().unwrap().remove(k);
    }
    f.reject(
        "post-admit-revise",
        "revise",
        revised,
        "coordination_reconcile_before_rework",
    );
    let view = progress(f.root(), &query(1003)).unwrap();
    assert_eq!(
        view["assignments"][0]["capsule_operations"]["admit"]["request_sha256"],
        receipt["request_sha256"]
    );
}

#[test]
fn prepublication_failure_preserves_exact_authority_and_does_not_bind_key() {
    struct WriteFails;
    impl storage::EvidenceIo for WriteFails {
        fn write(&self, _: &mut fs::File, _: &[u8]) -> std::io::Result<()> {
            Err(std::io::Error::other("controlled prepublication refusal"))
        }
    }
    let f = Fixture::new();
    let before = snapshot(f.root());
    let r = local(
        "no-publication",
        f.revision,
        "create_run",
        json!({"run_id":"fixture-run","owner":"owner","epic_ref":rf("epic"),"planning_ref":rf("planning"),"composer_assignment_id":"fixture-compose","required_contributions":[],"freshness_ms":100}),
    );
    assert_eq!(
        super::authority::apply_test_io(f.root(), &raw(&r), &operator(), &WriteFails)
            .err()
            .unwrap()
            .code(),
        "artifact_not_published"
    );
    assert_eq!(snapshot(f.root()), before);
    let l=lookup(f.root(),&raw(&json!({"contract":LOCAL,"authority_id":"fixture-authority","request_id":"no-publication"}))).unwrap();
    assert_eq!(l["outcome"], "not_found");
    let report = apply(f.root(), &raw(&r), &operator()).unwrap();
    assert_eq!(report.receipt["outcome"], "recorded");
}
