//! Independent review counterexamples and recovery cases; all native DTOs here
//! are controlled fixture evidence, never assertions of actual native execution.
use super::*;

fn payload(observation: Value) -> Value {
    json!({"assignment_id":"fixture-compose","attempt_id":"fixture-compose-1","observation":observation})
}
fn attempt_payload() -> Value {
    json!({"assignment_id":"fixture-compose","attempt_id":"fixture-compose-2","previous_attempt_id":"fixture-compose-1"})
}
fn at(f: &mut Fixture, key: &str, op: &str, p: Value, now: u64, reason: Option<&str>) {
    let mut request = local(key, f.revision, op, p);
    request["at_unix_ms"] = json!(now);
    let report = apply(f.root(), &raw(&request), &operator()).unwrap();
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
        reason.map_or(Value::Null, |s| json!(s))
    );
    f.revision += 1;
}
fn assignment(view: &Value, id: &str) -> Value {
    view["assignments"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["assignment_id"] == id)
        .unwrap()
        .clone()
}
fn unknown(f: &mut Fixture) {
    f.write("lost-ack", "mark_unknown", json!({"assignment_id":"fixture-compose","attempt_id":"fixture-compose-1","reason":"reconcile original operation before retry"}));
}
fn terminated(revision: u64) -> Value {
    let mut o = chain()["lookup_running"]["current"].clone();
    o["authority_revision"] = json!(revision);
    o["state"] = json!("terminated");
    o["terminal_cause"] = json!("completed");
    o["local_termination"] = json!("observed");
    o
}
fn rejection(mut receipt: Value, revision: u64, reservation: Value) -> Value {
    receipt["authority_revision"] = json!(revision);
    receipt["outcome"] = json!("rejected");
    receipt["reason"] = json!("controlled definitive rejection");
    receipt["facts"] =
        json!({"execution_authorized":false,"execution_id":null,"reservation_ref":reservation});
    wire::receipt(&receipt).unwrap();
    receipt
}

#[test]
fn receipt_revision_floor_prevents_stale_observation_from_clearing_unknown_or_retrying() {
    for case in ["reserve", "admit", "cancel", "cancel_rejected"] {
        let mut f = Fixture::prepared(json!([]));
        let c = chain();
        let mut o;
        let floor;
        if case == "reserve" {
            o = terminated(0);
            for k in ["admission_ref", "execution_id"] {
                o[k] = Value::Null;
            }
            o["local_termination"] = json!("observed_no_execution");
            floor = 1;
        } else {
            f.record("record_admission");
            o = terminated(1);
            floor = match case {
                "cancel" => {
                    f.record("record_cancel");
                    o["cancellation_ref"] = c["cancellation_ref"].clone();
                    o["authority_revision"] = json!(3);
                    4
                }
                "cancel_rejected" => {
                    f.write("denied-cancel", "record_cancel", json!({"assignment_id":"fixture-compose","attempt_id":"fixture-compose-1","request":c["cancel_request"],"receipt":rejection(c["cancel_receipt"].clone(),10,c["reservation_ref"].clone())}));
                    o["authority_revision"] = json!(9);
                    10
                }
                _ => 2,
            };
        }
        unknown(&mut f);
        f.reject(
            "stale-stop",
            "record_observation",
            payload(o.clone()),
            "coordination_observation_receipt_floor",
        );
        let view = progress(f.root(), &query(1003)).unwrap();
        assert_eq!(
            assignment(&view, "fixture-compose")["operational_phase"],
            "unknown"
        );
        assert!(assignment(&view, "fixture-compose")["observation"].is_null());
        f.reject(
            "unsafe-retry",
            "begin_attempt",
            attempt_payload(),
            "coordination_reconcile_before_retry",
        );
        o["authority_revision"] = json!(floor);
        f.write("causal-stop", "record_observation", payload(o));
        f.write("safe-retry", "begin_attempt", attempt_payload());
        assert_eq!(
            assignment(
                &progress(f.root(), &query(1003)).unwrap(),
                "fixture-compose"
            )["attempt_id"],
            "fixture-compose-2"
        );
    }
}

#[test]
fn native_admission_and_cancel_receipts_must_follow_all_prior_receipts() {
    let c = chain();
    let mut f = Fixture::prepared(json!([]));
    let mut rec = c["admit_receipt"].clone();
    rec["authority_revision"] = json!(1);
    f.reject("noncausal-admit", "record_admission", json!({"assignment_id":"fixture-compose","attempt_id":"fixture-compose-1","request":c["admit_request"],"receipt":rec}), "coordination_receipt_revision_regression");
    f.record("record_admission");
    let mut rec = c["cancel_receipt"].clone();
    rec["authority_revision"] = json!(2);
    f.reject("noncausal-cancel", "record_cancel", json!({"assignment_id":"fixture-compose","attempt_id":"fixture-compose-1","request":c["cancel_request"],"receipt":rec}), "coordination_receipt_revision_regression");
    f.record("record_cancel");
}

#[test]
fn later_receipt_invalidates_old_stop_eligibility_until_causal_terminal_convergence() {
    let mut f = Fixture::prepared(json!([]));
    f.record("record_admission");
    f.write(
        "completed-before-ack",
        "record_observation",
        payload(terminated(3)),
    );
    f.record("record_cancel");
    let view = progress(f.root(), &query(1003)).unwrap();
    let a = assignment(&view, "fixture-compose");
    assert_eq!(a["operational_phase"], "unknown");
    assert_eq!(a["observation_causal"], false);
    f.reject(
        "retry-before-convergence",
        "begin_attempt",
        attempt_payload(),
        "coordination_reconcile_before_retry",
    );
    let mut o = terminated(5);
    o["cancellation_ref"] = chain()["cancellation_ref"].clone();
    f.write("converge-cancel-ref", "record_observation", payload(o));
    let view = progress(f.root(), &query(1003)).unwrap();
    let a = assignment(&view, "fixture-compose");
    assert_eq!(a["observation_causal"], true);
    assert_eq!(a["observation"]["terminal_cause"], "completed");
    f.write(
        "linked-after-convergence",
        "begin_attempt",
        attempt_payload(),
    );
}

fn cancel_reserved(f: &mut Fixture) -> Value {
    let c = chain();
    let mut req = c["cancel_request"].clone();
    req["payload"]["execution_id"] = Value::Null;
    let mut rec = c["cancel_receipt"].clone();
    rec["authority_revision"] = json!(2);
    rec["request_sha256"] = json!(structured_hash("cancel", &req).unwrap());
    rec["facts"]["execution_id"] = Value::Null;
    rec["facts"]["local_termination"] = json!("observed_no_execution");
    rec["facts"]["capacity_released"] = json!(true);
    wire::pair(&req, &rec).unwrap();
    f.write("cancel-reserved", "record_cancel", json!({"assignment_id":"fixture-compose","attempt_id":"fixture-compose-1","request":req,"receipt":rec}));
    let mut o = terminated(3);
    o["admission_ref"] = Value::Null;
    o["execution_id"] = Value::Null;
    o["local_termination"] = json!("observed_no_execution");
    o["terminal_cause"] = json!("cancelled");
    o["cancellation_ref"] = wire::receipt_ref(&rec).unwrap();
    o
}

#[test]
fn only_current_uncancelled_nonterminal_reserved_composer_capacity_is_usable() {
    for disposition in [
        "cancel_ack",
        "cancel_terminal",
        "terminal_without_cancel",
        "admitted",
        "unknown",
        "stale_assignment",
    ] {
        let mut f = Fixture::prepared(json!([]));
        f.assign("child", "contribute");
        assert_eq!(
            progress(f.root(), &query(1003)).unwrap()["runs"][0]["structural_composition_eligible"],
            true
        );
        match disposition {
            "cancel_ack" => {
                cancel_reserved(&mut f);
            }
            "cancel_terminal" | "stale_assignment" => {
                let o = cancel_reserved(&mut f);
                f.write("cancel-stop", "record_observation", payload(o));
                if disposition == "stale_assignment" {
                    f.write("change-composer", "revise", json!({"assignment_id":"fixture-compose","ticket_ref":rf("changed"),"ticket_revision":2,"scope_ref":rf("scope"),"context_ref":rf("context"),"inputs_ref":rf("inputs")}));
                }
            }
            "terminal_without_cancel" => {
                let mut o = terminated(2);
                o["admission_ref"] = Value::Null;
                o["execution_id"] = Value::Null;
                o["local_termination"] = json!("observed_no_execution");
                f.write("no-execution", "record_observation", payload(o));
            }
            "admitted" => {
                f.record("record_admission");
            }
            _ => unknown(&mut f),
        }
        let view = progress(f.root(), &query(1003)).unwrap();
        assert_eq!(
            view["runs"][0]["structural_composition_eligible"], false,
            "{disposition}"
        );
        assert!(!assignment(&view, "fixture-compose")["reservation_ref"].is_null()); // historical receipt retained
        assert_eq!(view["native_qualified"], false);
        f.reject(
            "blocked-fanout",
            "begin_attempt",
            json!({"assignment_id":"child","attempt_id":"child-1","previous_attempt_id":null}),
            "coordination_reserve_composer_before_fanout",
        );
        if disposition != "admitted" {
            // already frozen admission has its own binding-conflict guard
            let c = chain();
            let reason = if matches!(
                disposition,
                "cancel_terminal" | "stale_assignment" | "terminal_without_cancel"
            ) {
                "coordination_admission_after_no_execution"
            } else {
                "coordination_composition_blocked"
            };
            f.reject("blocked-composition", "record_admission", json!({"assignment_id":"fixture-compose","attempt_id":"fixture-compose-1","request":c["admit_request"],"receipt":c["admit_receipt"]}), reason);
        }
    }
}

#[test]
fn fresh_result_and_unexpired_verification_are_required_for_positive_decisions() {
    for key in ["fixture-compose", "child"] {
        let mut f = Fixture::prepared(if key == "child" {
            json!(["child"])
        } else {
            json!([])
        });
        let seal_ref = if key == "child" {
            f.assign(key, "contribute");
            complete_contribution(&mut f, key)["seal_ref"].clone()
        } else {
            f.complete();
            chain()["seal_ref"].clone()
        };
        let p = json!({"assignment_id":key,"assignment_revision":1,"result_ref":seal_ref,"decision":"pass","evidence_ref":rf("verify")});
        at(&mut f, "pass", "verify", p.clone(), 1003, None);
        let mut human = p.clone();
        human["decision"] = json!("accept");
        human["evidence_ref"] = rf("human");
        at(
            &mut f,
            "accept",
            "human_decision",
            human.clone(),
            1003,
            None,
        );
        let stale = assignment(&progress(f.root(), &query(2000)).unwrap(), key);
        assert!(stale["candidate"].is_null());
        assert_eq!(stale["decisions"], json!([]));
        assert_eq!(stale["historical_decisions"].as_array().unwrap().len(), 2);
        assert!(stale["last_verified_event"].is_null());
        assert_eq!(stale["accepted_native_result"], false);
        let mut wide_query: Value = serde_json::from_slice(&query(2000)).unwrap();
        wide_query["max_age_ms"] = json!(10000);
        assert_eq!(
            assignment(&progress(f.root(), &raw(&wide_query)).unwrap(), key)["freshness"],
            "stale"
        );
        at(
            &mut f,
            "stale-pass",
            "verify",
            p.clone(),
            2000,
            Some("coordination_decision_freshness"),
        );
        at(
            &mut f,
            "stale-accept",
            "human_decision",
            human.clone(),
            2000,
            Some("coordination_decision_freshness"),
        );
        at(
            &mut f,
            "future-pass",
            "verify",
            p.clone(),
            900,
            Some("coordination_decision_freshness"),
        );
        // A fresh observation must not resurrect an expired verification/acceptance.
        let mut o = if key == "child" {
            contribution_chain(key, "child-1")["observation"].clone()
        } else {
            chain()["lookup_completed"]["current"].clone()
        };
        o["authority_revision"] = json!(6);
        o["observed_at_unix_ms"] = json!(2000);
        at(
            &mut f,
            "refresh",
            "record_observation",
            json!({"assignment_id":key,"attempt_id":if key == "child" {"child-1"} else {"fixture-compose-1"},"observation":o}),
            2000,
            None,
        );
        let refreshed = assignment(&progress(f.root(), &query(2000)).unwrap(), key);
        assert!(!refreshed["candidate"].is_null());
        assert_eq!(refreshed["decisions"], json!([]));
        at(
            &mut f,
            "expired-pass-cannot-accept",
            "human_decision",
            human.clone(),
            2000,
            Some("coordination_verification_required"),
        );
        at(&mut f, "new-pass", "verify", p, 2000, None);
        at(&mut f, "new-accept", "human_decision", human, 2000, None);
        let view = progress(f.root(), &query(2000)).unwrap();
        assert_eq!(
            assignment(&view, key)["decisions"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
        assert_eq!(
            assignment(&view, key)["historical_decisions"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
    }
}

#[test]
fn terminal_refresh_and_additive_seal_convergence_preserve_terminal_facts() {
    let mut f = Fixture::prepared(json!([]));
    f.record("record_admission");
    let mut o = terminated(3);
    f.write("terminated", "record_observation", payload(o.clone()));
    let mut bad = o.clone();
    bad["authority_revision"] = json!(4);
    bad["terminal_cause"] = json!("failed");
    f.reject(
        "rewrite-cause",
        "record_observation",
        payload(bad),
        "coordination_terminal_immutable",
    );
    o["observed_at_unix_ms"] = json!(1001);
    f.write(
        "same-revision-refresh",
        "record_observation",
        payload(o.clone()),
    );
    let mut bad = o.clone();
    bad["observed_at_unix_ms"] = json!(999);
    f.reject(
        "older-time",
        "record_observation",
        payload(bad),
        "coordination_observation_regression",
    );
    let c = chain();
    f.write("seal-later","record_result",json!({"assignment_id":"fixture-compose","attempt_id":"fixture-compose-1","seal":c["result_seal"],"result_utf8":"Fixture finding.\n","transcript_utf8":"{\"event\":1,\"type\":\"start\"}\n{\"event\":2,\"type\":\"finish\"}\n"}));
    let mut completed = c["lookup_completed"]["current"].clone();
    completed["cancellation_ref"] = Value::Null;
    completed["authority_revision"] = json!(3);
    f.reject(
        "new-facts-same-revision",
        "record_observation",
        payload(completed.clone()),
        "coordination_observation_regression",
    );
    completed["authority_revision"] = json!(4);
    f.write(
        "result-convergence",
        "record_observation",
        payload(completed.clone()),
    );
    completed["observed_at_unix_ms"] = json!(1003);
    f.write(
        "result-refresh",
        "record_observation",
        payload(completed.clone()),
    );
    let view = progress(f.root(), &query(1003)).unwrap();
    let a = assignment(&view, "fixture-compose");
    assert_eq!(a["candidate"], c["seal_ref"]);
    assert_eq!(a["observation"]["terminal_cause"], "completed");
    for (name, mut bad) in [
        ("lose-result", terminated(5)),
        ("reopen", c["lookup_running"]["current"].clone()),
    ] {
        bad["authority_revision"] = json!(5);
        bad["observed_at_unix_ms"] = json!(1003);
        f.reject(
            name,
            "record_observation",
            payload(bad),
            "coordination_terminal_immutable",
        );
    }
    let mut bad = completed;
    bad["execution_id"] = json!("foreign-execution");
    f.reject(
        "rewrite-identity",
        "record_observation",
        payload(bad),
        "coordination_observation_seal_binding",
    );
}

#[test]
fn definitive_first_reservation_rejection_allows_linked_retry_but_unknown_does_not() {
    for ambiguous in [false, true] {
        let mut f = Fixture::new();
        f.run(json!([]));
        f.assign("fixture-compose", "compose");
        f.begin();
        let c = chain();
        f.write("rejected-reserve", "record_reservation", json!({"assignment_id":"fixture-compose","attempt_id":"fixture-compose-1","request":c["reserve_request"],"receipt":rejection(c["reserve_receipt"].clone(),1,Value::Null)}));
        if ambiguous {
            unknown(&mut f);
            f.reject(
                "blocked-retry",
                "begin_attempt",
                attempt_payload(),
                "coordination_reconcile_before_retry",
            );
        } else {
            f.write("linked-retry", "begin_attempt", attempt_payload());
            let view = progress(f.root(), &query(1003)).unwrap();
            let a = assignment(&view, "fixture-compose");
            assert_eq!(a["attempt_id"], "fixture-compose-2");
            assert_eq!(a["previous_attempt_id"], "fixture-compose-1");
            let decision = lookup(f.root(), &raw(&json!({"contract":LOCAL,"authority_id":"fixture-authority","request_id":"rejected-reserve"}))).unwrap();
            assert_eq!(decision["outcome"], "found");
            assert_eq!(view["runs"][0]["structural_composition_eligible"], false);
        }
    }
    let mut f = Fixture::prepared(json!([]));
    let c = chain();
    f.write("rejected-admit", "record_admission", json!({"assignment_id":"fixture-compose","attempt_id":"fixture-compose-1","request":c["admit_request"],"receipt":rejection(c["admit_receipt"].clone(),2,c["reservation_ref"].clone())}));
    f.reject(
        "not-definitive",
        "begin_attempt",
        attempt_payload(),
        "coordination_reconcile_before_retry",
    );
}

#[test]
fn cancel_lookup_requires_same_reservation_and_execution_but_allows_completion_to_win() {
    let c = chain();
    let mut o = c["lookup_running"]["current"].clone();
    o["state"] = json!("cancel_requested");
    o["authority_revision"] = json!(4);
    o["cancellation_ref"] = c["cancellation_ref"].clone();
    let mut lookup = json!({"contract":CONTRACT,"selector":{"contract":CONTRACT,"caller":c["cancel_request"]["caller"],"target_operation":"cancel","request_id":c["cancel_request"]["request_id"]},"outcome":"found","receipt_ref":c["cancellation_ref"],"receipt":c["cancel_receipt"],"current":o});
    wire::lookup(&lookup, None).unwrap();
    for (field, value) in [
        ("reservation_ref", rf("foreign-reservation")),
        ("execution_id", json!("foreign-execution")),
    ] {
        let mut bad = lookup.clone();
        bad["current"][field] = value;
        assert_eq!(
            wire::lookup(&bad, None).unwrap_err().code(),
            "coordination_lookup_native_binding"
        );
    }
    lookup["current"] = c["lookup_completed"]["current"].clone();
    wire::lookup(&lookup, Some(&c["result_seal"])).unwrap();
    assert_eq!(lookup["current"]["terminal_cause"], "completed");
    assert_eq!(
        lookup["receipt"]["facts"]["local_termination"],
        "not_observed"
    );
}

#[test]
fn corrupt_selected_ledger_is_unknown_on_all_routes_but_malformed_request_is_invalid() {
    for corrupt in [Some(b"{".as_slice()), Some(b"{}".as_slice()), None] {
        let f = Fixture::prepared(json!([]));
        if let Some(bytes) = corrupt {
            fs::write(f.root().join("state/task-authority.json"), bytes).unwrap();
        } else {
            fs::rename(
                f.root().join(ledger::DIRECTORY),
                f.root().join("state/lost-task-ledger"),
            )
            .unwrap();
        }
        let file = f.root().join("request.json");
        for (op, req) in [
            (
                "apply",
                raw(&local(
                    "write",
                    f.revision,
                    "mark_unknown",
                    json!({"assignment_id":"fixture-compose","attempt_id":"fixture-compose-1","reason":"unknown"}),
                )),
            ),
            ("progress", query(1003)),
            (
                "lookup",
                raw(
                    &json!({"contract":LOCAL,"authority_id":"fixture-authority","request_id":"reserve"}),
                ),
            ),
        ] {
            fs::write(&file, req).unwrap();
            let before = snapshot(f.root());
            let result = command(op, f.root(), &file, Some("owner"), true);
            assert_eq!(result.exit_code, 2, "{op}: {}", result.stdout);
            let value: Value = serde_json::from_str(&result.stdout).unwrap();
            assert_eq!(value["outcome"], "unknown");
            assert_eq!(
                value["reason"],
                "coordination_selected_ledger_unavailable_or_corrupt"
            );
            assert_eq!(snapshot(f.root()), before);
        }
        fs::write(&file, b"{}").unwrap();
        let before = snapshot(f.root());
        let result = command("apply", f.root(), &file, Some("owner"), true);
        assert_eq!(result.exit_code, 1);
        assert_eq!(snapshot(f.root()), before);
    }
}

#[test]
fn composer_review_horizon_covers_its_selected_contributions_and_cannot_be_renewed_by_refresh() {
    let mut f = Fixture::prepared(json!(["child"]));
    f.assign("child", "contribute");
    let child = complete_contribution(&mut f, "child");
    f.complete();
    let c = chain();
    let p = json!({"assignment_id":"fixture-compose","assignment_revision":1,"result_ref":c["seal_ref"],"decision":"pass","evidence_ref":rf("check")});
    at(&mut f, "original-pass", "verify", p.clone(), 1003, None);
    let mut own = c["lookup_completed"]["current"].clone();
    own["authority_revision"] = json!(6);
    own["observed_at_unix_ms"] = json!(1100);
    at(
        &mut f,
        "refresh-composer",
        "record_observation",
        payload(own),
        1100,
        None,
    );
    at(
        &mut f,
        "expired-input-pass",
        "verify",
        p.clone(),
        1103,
        Some("coordination_decision_freshness"),
    );
    let mut o = child["observation"].clone();
    o["authority_revision"] = json!(6);
    o["observed_at_unix_ms"] = json!(1104);
    at(
        &mut f,
        "refresh-input",
        "record_observation",
        json!({"assignment_id":"child","attempt_id":"child-1","observation":o}),
        1104,
        None,
    );
    let mut human = p.clone();
    human["decision"] = json!("accept");
    at(
        &mut f,
        "expired-review-accept",
        "human_decision",
        human.clone(),
        1104,
        Some("coordination_verification_required"),
    );
    at(&mut f, "new-review", "verify", p, 1104, None);
    at(&mut f, "new-accept", "human_decision", human, 1104, None);
    let a = assignment(
        &progress(f.root(), &query(1104)).unwrap(),
        "fixture-compose",
    );
    assert_eq!(a["historical_decisions"].as_array().unwrap().len(), 1);
    assert_eq!(a["historical_decisions"][0]["valid_until_unix_ms"], 1102);
    assert_eq!(a["decisions"][0]["valid_until_unix_ms"], 1200);
    assert_eq!(a["decisions"][1]["valid_until_unix_ms"], 1200);
    assert_eq!(a["accepted_native_result"], false);
}
