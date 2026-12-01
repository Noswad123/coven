//! Continuation-03 counterexamples and recovery, using controlled fixture imports.
use super::*;

fn at(f: &mut Fixture, key: &str, op: &str, p: Value, now: u64, reason: Option<&str>) {
    let mut req = local(key, f.revision, op, p);
    req["at_unix_ms"] = json!(now);
    let report = apply(f.root(), &raw(&req), &operator()).unwrap();
    assert_eq!(report.delivery, Delivery::Committed);
    assert_eq!(
        report.receipt["outcome"],
        if reason.is_some() {
            "rejected"
        } else {
            "recorded"
        },
        "{}",
        report.receipt
    );
    assert_eq!(
        report.receipt["reason"],
        reason.map_or(Value::Null, |r| json!(r))
    );
    f.revision += 1;
}
fn assignment(view: &Value, key: &str) -> Value {
    view["assignments"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["assignment_id"] == key)
        .unwrap()
        .clone()
}
fn decision(key: &str, result: &Value, choice: &str) -> Value {
    json!({"assignment_id":key,"assignment_revision":1,"result_ref":result,"decision":choice,"evidence_ref":rf(choice)})
}
fn observation(o: Value) -> Value {
    json!({"assignment_id":"fixture-compose","attempt_id":"fixture-compose-1","observation":o})
}
fn refresh(f: &mut Fixture, now: u64, revision: u64) {
    let mut o = chain()["lookup_completed"]["current"].clone();
    o["observed_at_unix_ms"] = json!(now);
    o["authority_revision"] = json!(revision);
    at(
        f,
        "refresh",
        "record_observation",
        observation(o),
        now,
        None,
    );
}
fn result(seal: Value) -> Value {
    json!({"assignment_id":"fixture-compose","attempt_id":"fixture-compose-1","seal":seal,"result_utf8":"Fixture finding.\n","transcript_utf8":"{\"event\":1,\"type\":\"start\"}\n{\"event\":2,\"type\":\"finish\"}\n"})
}
fn terminal(cause: &str, revision: u64) -> Value {
    let mut o = chain()["lookup_running"]["current"].clone();
    o["state"] = json!("terminated");
    o["local_termination"] = json!("observed");
    o["terminal_cause"] = json!(cause);
    o["authority_revision"] = json!(revision);
    o
}

#[test]
fn acceptance_binds_exact_supporting_pass_and_cannot_outlive_its_horizon() {
    let mut f = Fixture::prepared(json!([]));
    f.complete();
    let c = chain();
    at(
        &mut f,
        "pass",
        "verify",
        decision("fixture-compose", &c["seal_ref"], "pass"),
        1003,
        None,
    );
    refresh(&mut f, 1100, 6);
    at(
        &mut f,
        "accept",
        "human_decision",
        decision("fixture-compose", &c["seal_ref"], "accept"),
        1101,
        None,
    );
    let a = assignment(
        &progress(f.root(), &query(1101)).unwrap(),
        "fixture-compose",
    );
    let pass = &a["decisions"][0];
    let accept = &a["decisions"][1];
    assert_eq!(accept["valid_until_unix_ms"], 1102);
    assert_eq!(accept["supporting_verification_ref"], pass["decision_ref"]);
    assert_eq!(pass["decision_ref"]["id"], "pass");
    assert_eq!(pass["evidence_observed_at_unix_ms"], 1002);
    let mut bytes = pass.clone();
    let reference = bytes
        .as_object_mut()
        .unwrap()
        .remove("decision_ref")
        .unwrap();
    assert_eq!(
        reference["sha256"],
        structured_hash("coordination", &bytes).unwrap()
    );
    let a = assignment(
        &progress(f.root(), &query(1103)).unwrap(),
        "fixture-compose",
    );
    assert_eq!(a["decisions"], json!([]));
    assert_eq!(a["historical_decisions"].as_array().unwrap().len(), 2);
    assert!(a["last_verified_event"].is_null());
    assert_eq!(a["accepted_native_result"], false);
}

#[test]
fn failed_or_deferred_verification_invalidates_dependent_acceptance_without_rebinding() {
    for superseding in ["fail", "deferred"] {
        let mut f = Fixture::prepared(json!([]));
        f.complete();
        let c = chain();
        at(
            &mut f,
            "original-pass",
            "verify",
            decision("fixture-compose", &c["seal_ref"], "pass"),
            1003,
            None,
        );
        at(
            &mut f,
            "original-accept",
            "human_decision",
            decision("fixture-compose", &c["seal_ref"], "accept"),
            1004,
            None,
        );
        at(
            &mut f,
            "supersede",
            "verify",
            decision("fixture-compose", &c["seal_ref"], superseding),
            1005,
            None,
        );
        let a = assignment(
            &progress(f.root(), &query(1005)).unwrap(),
            "fixture-compose",
        );
        assert!(
            !a["decisions"]
                .as_array()
                .unwrap()
                .iter()
                .any(|d| d["payload"]["decision"] == "accept")
        );
        let old = a["historical_decisions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|d| d["payload"]["decision"] == "accept")
            .unwrap()
            .clone();
        at(
            &mut f,
            "new-pass",
            "verify",
            decision("fixture-compose", &c["seal_ref"], "pass"),
            1006,
            None,
        );
        let a = assignment(
            &progress(f.root(), &query(1006)).unwrap(),
            "fixture-compose",
        );
        assert!(
            !a["decisions"]
                .as_array()
                .unwrap()
                .iter()
                .any(|d| d["payload"]["decision"] == "accept")
        );
        at(
            &mut f,
            "new-accept",
            "human_decision",
            decision("fixture-compose", &c["seal_ref"], "accept"),
            1007,
            None,
        );
        let a = assignment(
            &progress(f.root(), &query(1007)).unwrap(),
            "fixture-compose",
        );
        let new = a["decisions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|d| d["payload"]["decision"] == "accept")
            .unwrap();
        assert_eq!(new["supporting_verification_ref"]["id"], "new-pass");
        assert_ne!(
            new["supporting_verification_ref"],
            old["supporting_verification_ref"]
        );
    }
}

#[test]
fn narrow_query_tightens_candidate_decisions_and_selected_inputs_without_mutating_policy() {
    let mut f = Fixture::prepared(json!(["child"]));
    f.assign("child", "contribute");
    let c = complete_contribution(&mut f, "child");
    at(
        &mut f,
        "pass",
        "verify",
        decision("child", &c["seal_ref"], "pass"),
        1003,
        None,
    );
    at(
        &mut f,
        "accept",
        "human_decision",
        decision("child", &c["seal_ref"], "accept"),
        1004,
        None,
    );
    let before = snapshot(f.root());
    let view = progress(f.root(), &query(1050)).unwrap();
    assert_eq!(view["runs"][0]["structural_composition_eligible"], true);
    assert!(!assignment(&view, "child")["candidate"].is_null());
    let mut q: Value = serde_json::from_slice(&query(1050)).unwrap();
    q["max_age_ms"] = json!(1);
    let narrow = progress(f.root(), &raw(&q)).unwrap();
    let a = assignment(&narrow, "child");
    assert_eq!(a["freshness"], "stale");
    assert!(a["candidate"].is_null());
    assert_eq!(a["decisions"], json!([]));
    assert_eq!(a["historical_decisions"].as_array().unwrap().len(), 2);
    assert!(a["last_verified_event"].is_null());
    assert_eq!(narrow["runs"][0]["structural_composition_eligible"], false);
    assert_eq!(narrow["runs"][0]["run"]["freshness_ms"], 100);
    assert_eq!(snapshot(f.root()), before);
    // Query age never changes the run policy applied by an explicit mutator.
    at(
        &mut f,
        "run-policy-pass",
        "verify",
        decision("child", &c["seal_ref"], "pass"),
        1050,
        None,
    );
    let native = chain();
    at(
        &mut f,
        "run-policy-admit",
        "record_admission",
        json!({"assignment_id":"fixture-compose","attempt_id":"fixture-compose-1","request":native["admit_request"],"receipt":native["admit_receipt"]}),
        1050,
        None,
    );
    q["now_unix_ms"] = json!(1103);
    q["max_age_ms"] = json!(10000);
    let wide = progress(f.root(), &raw(&q)).unwrap();
    assert!(assignment(&wide, "child")["candidate"].is_null());
    assert_eq!(assignment(&wide, "child")["decisions"], json!([]));
}

#[test]
fn fresh_candidate_refresh_does_not_refresh_positive_decision_basis_under_narrow_query() {
    let mut f = Fixture::prepared(json!([]));
    f.complete();
    let c = chain();
    at(
        &mut f,
        "pass",
        "verify",
        decision("fixture-compose", &c["seal_ref"], "pass"),
        1003,
        None,
    );
    at(
        &mut f,
        "accept",
        "human_decision",
        decision("fixture-compose", &c["seal_ref"], "accept"),
        1004,
        None,
    );
    refresh(&mut f, 1050, 6);
    let mut q: Value = serde_json::from_slice(&query(1050)).unwrap();
    q["max_age_ms"] = json!(1);
    let a = assignment(&progress(f.root(), &raw(&q)).unwrap(), "fixture-compose");
    assert!(!a["candidate"].is_null());
    assert_eq!(a["freshness"], "fresh_persisted_only");
    assert_eq!(a["decisions"], json!([]));
    assert!(a["last_verified_event"].is_null());
    assert_eq!(a["historical_decisions"].as_array().unwrap().len(), 2);
}

#[test]
fn narrow_query_invalidates_composer_candidate_when_selected_input_is_stale_but_own_result_is_fresh()
 {
    let mut f = Fixture::prepared(json!(["child"]));
    f.assign("child", "contribute");
    complete_contribution(&mut f, "child");
    f.complete();
    refresh(&mut f, 1050, 6);
    assert!(
        !assignment(
            &progress(f.root(), &query(1050)).unwrap(),
            "fixture-compose"
        )["candidate"]
            .is_null()
    );
    let mut q: Value = serde_json::from_slice(&query(1050)).unwrap();
    q["max_age_ms"] = json!(1);
    let view = progress(f.root(), &raw(&q)).unwrap();
    let a = assignment(&view, "fixture-compose");
    assert_eq!(a["freshness"], "fresh_persisted_only");
    assert!(a["candidate"].is_null());
    assert!(
        view["runs"][0]["blockers"]
            .as_array()
            .unwrap()
            .contains(&json!("required_contribution:child"))
    );
}

#[test]
fn conflicting_late_seal_is_rejected_before_immutable_slot_and_corrected_seal_can_converge() {
    for cause in ["completed", "failed", "cancelled"] {
        let mut f = Fixture::prepared(json!([]));
        f.record("record_admission");
        f.write(
            "terminal",
            "record_observation",
            observation(terminal(cause, 3)),
        );
        let mut bad = chain()["result_seal"].clone();
        bad["terminal_cause"] = json!(if cause == "completed" {
            "failed"
        } else {
            "completed"
        });
        f.reject(
            "conflicting-seal",
            "record_result",
            result(bad),
            "coordination_terminal_seal_conflict",
        );
        let a = assignment(
            &progress(f.root(), &query(1003)).unwrap(),
            "fixture-compose",
        );
        assert!(a["sealed_result_ref"].is_null());
        let mut seal = chain()["result_seal"].clone();
        seal["terminal_cause"] = json!(cause);
        f.write("consistent-seal", "record_result", result(seal.clone()));
        let mut o = terminal(cause, 4);
        o["state"] = json!("result_available");
        o["result_ref"] = wire::seal_ref(&seal).unwrap();
        f.write(
            "consistent-convergence",
            "record_observation",
            observation(o),
        );
        let a = assignment(
            &progress(f.root(), &query(1003)).unwrap(),
            "fixture-compose",
        );
        assert_eq!(a["observation"]["terminal_cause"], cause);
        assert_eq!(a["sealed_result_ref"], wire::seal_ref(&seal).unwrap());
        f.write("safe-linked-retry","begin_attempt",json!({"assignment_id":"fixture-compose","attempt_id":"fixture-compose-2","previous_attempt_id":"fixture-compose-1"}));
    }
}

#[test]
fn terminal_after_seal_checks_cause_even_with_null_result_ref_and_allows_earlier_nonterminal_evidence()
 {
    let mut f = Fixture::prepared(json!([]));
    f.record("record_admission");
    let c = chain();
    f.write(
        "seal-first",
        "record_result",
        result(c["result_seal"].clone()),
    );
    f.write(
        "earlier-running",
        "record_observation",
        observation(c["lookup_running"]["current"].clone()),
    );
    let bad = terminal("failed", 4);
    assert_eq!(
        wire::observation(&bad, Some(&c["result_seal"]))
            .unwrap_err()
            .code(),
        "coordination_terminal_seal_conflict"
    );
    f.reject(
        "conflicting-terminal",
        "record_observation",
        observation(bad),
        "coordination_terminal_seal_conflict",
    );
    let a = assignment(
        &progress(f.root(), &query(1003)).unwrap(),
        "fixture-compose",
    );
    assert_eq!(a["observation"]["state"], "running");
    f.write(
        "consistent-terminal",
        "record_observation",
        observation(terminal("completed", 4)),
    );
    let mut o = terminal("completed", 5);
    o["state"] = json!("result_available");
    o["result_ref"] = c["seal_ref"].clone();
    f.write("result-available", "record_observation", observation(o));
    assert_eq!(
        assignment(
            &progress(f.root(), &query(1003)).unwrap(),
            "fixture-compose"
        )["candidate"],
        c["seal_ref"]
    );
}

fn reserved(purpose: &str) -> (Fixture, Value, String, String) {
    if purpose == "compose" {
        return (
            Fixture::prepared(json!([])),
            chain(),
            "fixture-compose".into(),
            "fixture-compose-1".into(),
        );
    }
    let mut f = Fixture::prepared(json!([]));
    let key = "worker";
    let attempt = "worker-1";
    f.assign(key, purpose);
    f.write(
        "begin-worker",
        "begin_attempt",
        json!({"assignment_id":key,"attempt_id":attempt,"previous_attempt_id":null}),
    );
    let mut c = contribution_chain(key, attempt);
    c["reserve_request"]["payload"]["purpose"] = json!(purpose);
    c["reserve_receipt"]["request_sha256"] =
        json!(structured_hash("reserve", &c["reserve_request"]).unwrap());
    c["reservation_ref"] = wire::receipt_ref(&c["reserve_receipt"]).unwrap();
    c["admit_request"]["payload"]["reservation_ref"] = c["reservation_ref"].clone();
    c["admit_receipt"]["facts"]["reservation_ref"] = c["reservation_ref"].clone();
    c["admit_receipt"]["request_sha256"] =
        json!(structured_hash("admit", &c["admit_request"]).unwrap());
    wire::pair(&c["reserve_request"], &c["reserve_receipt"]).unwrap();
    wire::pair(&c["admit_request"], &c["admit_receipt"]).unwrap();
    f.write("reserve-worker","record_reservation",json!({"assignment_id":key,"attempt_id":attempt,"request":c["reserve_request"],"receipt":c["reserve_receipt"]}));
    (f, c, key.into(), attempt.into())
}

#[test]
fn successful_admission_after_terminal_no_execution_is_rejected_for_all_purposes_without_wedging_retry()
 {
    for purpose in ["contribute", "investigate", "verify", "compose"] {
        let (mut f, c, key, attempt) = reserved(purpose);
        let mut o = terminal("failed", 2);
        o["caller"] = c["reserve_request"]["caller"].clone();
        o["reservation_ref"] = c["reservation_ref"].clone();
        for k in ["native_session_id", "native_task_id"] {
            o[k] = c["reserve_receipt"]["facts"][k].clone();
        }
        o["admission_ref"] = Value::Null;
        o["execution_id"] = Value::Null;
        o["local_termination"] = json!("observed_no_execution");
        f.write(
            "no-execution",
            "record_observation",
            json!({"assignment_id":key,"attempt_id":attempt,"observation":o}),
        );
        let mut rec = c["admit_receipt"].clone();
        rec["authority_revision"] = json!(3);
        f.reject("contradictory-admission","record_admission",json!({"assignment_id":key,"attempt_id":attempt,"request":c["admit_request"],"receipt":rec}),"coordination_admission_after_no_execution");
        let a = assignment(&progress(f.root(), &query(1003)).unwrap(), &key);
        assert!(a["admission_ref"].is_null());
        assert_eq!(a["observation_causal"], true);
        f.write("not-wedged","begin_attempt",json!({"assignment_id":key,"attempt_id":format!("{key}-2"),"previous_attempt_id":attempt}));
    }
}

#[test]
fn late_admission_rejection_can_reconcile_no_execution_and_nonterminal_reservation_can_admit() {
    for purpose in ["contribute", "investigate", "verify", "compose"] {
        for rejected in [true, false] {
            let (mut f, c, key, attempt) = reserved(purpose);
            let mut o = terminal("failed", 2);
            o["caller"] = c["reserve_request"]["caller"].clone();
            o["reservation_ref"] = c["reservation_ref"].clone();
            for k in ["native_session_id", "native_task_id"] {
                o[k] = c["reserve_receipt"]["facts"][k].clone();
            }
            o["admission_ref"] = Value::Null;
            o["execution_id"] = Value::Null;
            o["local_termination"] = json!(if rejected {
                "observed_no_execution"
            } else {
                "not_observed"
            });
            if !rejected {
                o["state"] = json!("reserved");
                o["terminal_cause"] = Value::Null;
            }
            f.write(
                "prior-facts",
                "record_observation",
                json!({"assignment_id":key,"attempt_id":attempt,"observation":o}),
            );
            let mut rec = c["admit_receipt"].clone();
            rec["authority_revision"] = json!(3);
            if rejected {
                rec["outcome"] = json!("rejected");
                rec["reason"] = json!("no execution admitted");
                rec["facts"] = json!({"execution_authorized":false,"execution_id":null,"reservation_ref":c["reservation_ref"]});
            }
            f.write("late-admit-decision","record_admission",json!({"assignment_id":key,"attempt_id":attempt,"request":c["admit_request"],"receipt":rec}));
            if rejected {
                f.reject("before-reconcile","begin_attempt",json!({"assignment_id":key,"attempt_id":format!("{key}-2"),"previous_attempt_id":attempt}),"coordination_reconcile_before_retry");
                o["authority_revision"] = json!(4);
                f.write(
                    "causal-no-execution",
                    "record_observation",
                    json!({"assignment_id":key,"attempt_id":attempt,"observation":o}),
                );
                f.write("safe-retry","begin_attempt",json!({"assignment_id":key,"attempt_id":format!("{key}-2"),"previous_attempt_id":attempt}));
            } else {
                assert!(
                    !assignment(&progress(f.root(), &query(1003)).unwrap(), &key)["admission_ref"]
                        .is_null()
                );
            }
        }
    }
}

#[test]
fn late_rejected_admission_after_reserved_cancellation_preserves_terminal_retry_reconciliation() {
    let mut f = Fixture::prepared(json!([]));
    let c = chain();
    let mut req = c["cancel_request"].clone();
    req["payload"]["execution_id"] = Value::Null;
    let mut rec = c["cancel_receipt"].clone();
    rec["request_sha256"] = json!(structured_hash("cancel", &req).unwrap());
    rec["authority_revision"] = json!(2);
    rec["facts"]["execution_id"] = Value::Null;
    rec["facts"]["local_termination"] = json!("observed_no_execution");
    rec["facts"]["capacity_released"] = json!(true);
    f.write("cancel-reserved","record_cancel",json!({"assignment_id":"fixture-compose","attempt_id":"fixture-compose-1","request":req,"receipt":rec}));
    let mut o = terminal("cancelled", 3);
    o["local_termination"] = json!("observed_no_execution");
    o["admission_ref"] = Value::Null;
    o["execution_id"] = Value::Null;
    o["cancellation_ref"] = wire::receipt_ref(&rec).unwrap();
    f.write("cancel-stop", "record_observation", observation(o.clone()));
    let mut rejection = c["admit_receipt"].clone();
    rejection["authority_revision"] = json!(4);
    rejection["outcome"] = json!("rejected");
    rejection["reason"] = json!("already cancelled without execution");
    rejection["facts"] = json!({"execution_authorized":false,"execution_id":null,"reservation_ref":c["reservation_ref"]});
    f.write("late-rejection","record_admission",json!({"assignment_id":"fixture-compose","attempt_id":"fixture-compose-1","request":c["admit_request"],"receipt":rejection}));
    o["authority_revision"] = json!(5);
    f.write(
        "reconciled-cancel-stop",
        "record_observation",
        observation(o),
    );
    f.write("retry","begin_attempt",json!({"assignment_id":"fixture-compose","attempt_id":"fixture-compose-2","previous_attempt_id":"fixture-compose-1"}));
}
