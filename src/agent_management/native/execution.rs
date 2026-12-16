use super::*;

pub(super) fn params(value: &Value, envelope: bool) -> Result<Value> {
    require(
        value
            .as_object()
            .is_some_and(|o| o.len() == 7 + usize::from(envelope)),
        "agent_invalid_schema",
    )?;
    if envelope {
        require(
            value["contract"] == "djinn.native-events.v2",
            "agent_contract_mismatch",
        )?;
    }
    // Reuse the closed v1 identity and sequence validator, without admitting v2 in v1.
    let base = json!({"instance_id":value["instance_id"],"session_id":value["session_id"],
        "sequence":value["sequence"],"event":"session.updated"});
    let mut result = super::params(&base, false)?;
    require(
        value["event"] == "session.execution"
            && matches!(
                value["activity"].as_str(),
                Some("busy" | "retry" | "idle" | "unknown")
            ),
        "agent_invalid_schema",
    )?;
    let operation = &value["operation"];
    if !operation.is_null() {
        require(
            operation.as_object().is_some_and(|o| o.len() == 6)
                && uuid(text(operation, "instance_id")?)
                && uuid(text(operation, "run_id")?)
                && operation["order"]
                    .as_u64()
                    .is_some_and(|n| (1..=9_007_199_254_740_991).contains(&n))
                && operation["age_ms"].as_u64().is_some_and(|n| n <= 30_000)
                && matches!(
                    (text(operation, "state")?, text(operation, "reason")?),
                    ("running", "run_started")
                        | ("succeeded", "response_completed")
                        | ("failed", "run_failed" | "response_truncated")
                        | ("cancelled", "run_cancelled")
                        | ("abandoned", "run_abandoned")
                ),
            "agent_invalid_schema",
        )?;
    }
    let pending = value["pending"]
        .as_array()
        .ok_or(Error("agent_invalid_schema"))?;
    require(pending.len() <= 128, "agent_invalid_schema")?;
    let mut keys = std::collections::BTreeSet::new();
    for item in pending {
        require(
            item.as_object().is_some_and(|o| o.len() == 3)
                && matches!(text(item, "kind")?, "permission" | "question")
                && uuid(text(item, "occurrence_id")?)
                && keys.insert((text(item, "kind")?, identifier(text(item, "request_id")?)?)),
            "agent_invalid_schema",
        )?;
    }
    // Exact key checking also rejects missing operation (which indexes as null).
    require(
        value.as_object().unwrap().keys().all(|k| {
            matches!(
                k.as_str(),
                "instance_id"
                    | "session_id"
                    | "sequence"
                    | "event"
                    | "activity"
                    | "operation"
                    | "pending"
            ) || envelope && k == "contract"
        }),
        "agent_invalid_schema",
    )?;
    for key in ["event", "activity", "operation", "pending"] {
        result[key] = value[key].clone();
    }
    Ok(result)
}

#[derive(Default)]
pub(super) struct Execution {
    instance: Option<String>,
    retired: std::collections::BTreeSet<String>,
    order: u64,
    run: String,
    settled: bool,
    settlement_end: Option<Instant>,
    fenced_out: bool,
    evidence: Option<(String, String, Instant)>,
}

impl Execution {
    pub(super) fn fact(&self) -> Option<(&'static str, Instant)> {
        self.evidence.as_ref().map(|(state, _, end)| {
            (
                if state == "running" {
                    "working"
                } else {
                    "idle"
                },
                *end,
            )
        })
    }
    pub(super) fn invalidate(&mut self) {
        self.evidence = None;
    }

    pub(super) fn supersede_result(&mut self, now: Instant) {
        if self.settled {
            self.invalidate();
            // Busy activity can reveal newer work even without its ownership.
            // Keep the fence, but never let that old result become fresh again.
            self.settlement_end = Some(self.settlement_end.map_or(now, |end| end.min(now)));
        }
    }

    pub(super) fn apply(&mut self, op: &Value, now: Instant) -> Result<()> {
        if op.is_null() {
            return Ok(());
        }
        require(!self.fenced_out, "agent_capacity")?;
        let instance = text(op, "instance_id")?;
        let run = text(op, "run_id")?;
        let order = op["order"].as_u64().unwrap();
        let state = text(op, "state")?;
        let replacement = self.instance.as_deref() != Some(instance);
        require(!self.retired.contains(instance), "agent_stale_execution")?;
        if replacement {
            if self.instance.is_some() && self.retired.len() == 128 {
                self.fenced_out = true;
                self.invalidate();
                return Err(Error("agent_capacity"));
            }
        } else {
            require(
                order >= self.order
                    && (order != self.order || run == self.run)
                    && !(order == self.order && self.settled && state == "running"),
                "agent_stale_execution",
            )?;
        }
        let new_work = replacement || order > self.order;
        if replacement {
            if let Some(old) = self.instance.replace(instance.to_owned()) {
                self.retired.insert(old);
            }
        }
        if new_work {
            self.evidence = None;
            self.settled = false;
            self.settlement_end = None;
        }
        self.order = order;
        self.run = run.to_owned();
        self.settled |= state != "running";
        let budget = if state == "running" {
            30_000
        } else {
            30_000u64
                .saturating_sub(op["age_ms"].as_u64().unwrap())
                .saturating_sub(1900)
        };
        let mut end = now + Duration::from_millis(budget);
        // Revalidation can shorten a settlement, never restart its original clock.
        if state != "running" {
            if let Some(previous) = self.settlement_end {
                end = end.min(previous);
            }
            self.settlement_end = Some(end);
        }
        self.evidence = Some((state.to_owned(), text(op, "reason")?.to_owned(), end));
        Ok(())
    }
}

impl Observation {
    pub(super) fn semantic(&self, now: Instant) -> Option<(&str, &str, Instant)> {
        if self.ended.is_some() {
            return None;
        }
        let waits: Vec<_> = self
            .pending
            .iter()
            .filter(|(_, p)| fresh(p.at, now))
            .collect();
        if !waits.is_empty() {
            let permission = waits.iter().any(|((kind, _), _)| kind == "permission");
            let question = waits.iter().any(|((kind, _), _)| kind == "question");
            return Some((
                "attention",
                match (permission, question) {
                    (true, true) => "Input and approval required",
                    (true, false) => "Approval required",
                    _ => "Input required",
                },
                waits
                    .iter()
                    .map(|(_, p)| p.at + EVIDENCE_TTL)
                    .min()
                    .unwrap(),
            ));
        }
        let (state, reason, end) = self.execution.evidence.as_ref()?;
        if now >= *end {
            return None;
        }
        Some((
            match state.as_str() {
                "running" => "running",
                "succeeded" => "success",
                "failed" => "error",
                _ => "neutral",
            },
            match reason.as_str() {
                "response_truncated" => "Response truncated: output limit reached",
                "response_completed" => "Response completed",
                "run_failed" => "Run failed",
                "run_cancelled" => "Run cancelled",
                "run_abandoned" => "Run abandoned",
                _ => "Run started",
            },
            *end,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn capture() -> Value {
        serde_json::from_str(include_str!(
            "../../../tests/fixtures/native_execution/succeeded.json"
        ))
        .unwrap()
    }
    fn legacy() -> Value {
        json!({"records":[],"server_epoch":"a".repeat(32)})
    }
    fn send(store: &mut NativeStore, p: &Value, now: Instant) -> Result<Value> {
        store.report_v2(&params(p, true)?, now)
    }
    fn semantics(store: &NativeStore, now: Instant) -> Value {
        store
            .publisher_projection(legacy(), now, &BTreeMap::new())
            .get("_publisher_semantics")
            .cloned()
            .unwrap_or(json!([]))
    }

    #[test]
    fn closed_capture_and_v1_remains_closed() {
        let p = capture();
        assert!(params(&p, true).is_ok());
        assert!(super::super::params(&p, true).is_err());
        for key in [
            "contract",
            "instance_id",
            "session_id",
            "sequence",
            "event",
            "activity",
            "operation",
            "pending",
        ] {
            let mut bad = p.clone();
            bad.as_object_mut().unwrap().remove(key);
            assert!(params(&bad, true).is_err(), "{key}");
        }
        for path in ["extra", "operation.extra"] {
            let mut bad = p.clone();
            if path.contains('.') {
                bad["operation"]["extra"] = json!(true);
            } else {
                bad["extra"] = json!(true);
            }
            assert!(params(&bad, true).is_err());
        }
        for (field, value) in [
            ("age_ms", json!(30001)),
            ("age_ms", json!(-1)),
            ("order", json!(0)),
            ("state", json!("paused")),
            ("reason", json!("arbitrary")),
        ] {
            let mut bad = p.clone();
            bad["operation"][field] = value;
            assert!(params(&bad, true).is_err());
        }
        let mut bad = p.clone();
        bad["pending"] = json!([{"kind":"question","request_id":"q","occurrence_id":"bad"}]);
        assert!(params(&bad, true).is_err());
    }

    #[test]
    fn outcomes_and_original_age_expiry() {
        let now = Instant::now();
        for (state, reason, status) in [
            ("succeeded", "response_completed", "success"),
            ("failed", "response_truncated", "error"),
            ("failed", "run_failed", "error"),
            ("cancelled", "run_cancelled", "neutral"),
            ("abandoned", "run_abandoned", "neutral"),
        ] {
            let mut store = NativeStore::default();
            let mut p = capture();
            p["operation"]["state"] = json!(state);
            p["operation"]["reason"] = json!(reason);
            p["operation"]["age_ms"] = json!(28_000);
            send(&mut store, &p, now).unwrap();
            assert_eq!(semantics(&store, now)[0]["state"], status);
            if reason == "response_truncated" {
                assert_eq!(
                    semantics(&store, now)[0]["reason"],
                    "Response truncated: output limit reached"
                );
            }
            let public = store.projection(legacy(), now);
            validate_control_result("observations", &public).unwrap();
            assert!(public.get("_publisher_semantics").is_none());
            p["sequence"] = json!(2);
            p["operation"]["age_ms"] = json!(0);
            send(&mut store, &p, now + Duration::from_millis(50)).unwrap();
            assert!(
                semantics(&store, now + Duration::from_millis(100))
                    .as_array()
                    .unwrap()
                    .is_empty()
            );
        }
        let mut store = NativeStore::default();
        let mut p = capture();
        p["operation"]["age_ms"] = json!(28_100);
        send(&mut store, &p, now).unwrap();
        assert!(semantics(&store, now).as_array().unwrap().is_empty());
    }

    #[test]
    fn execution_fences_survive_gaps_expiry_and_replacement() {
        let now = Instant::now();
        let mut store = NativeStore::default();
        let mut p = capture();
        send(&mut store, &p, now).unwrap();
        assert!(send(&mut store, &p, now).is_err());
        p["sequence"] = json!(2);
        p["operation"]["state"] = json!("running");
        p["operation"]["reason"] = json!("run_started");
        assert!(send(&mut store, &p, now).is_err());
        p["sequence"] = json!(3);
        p["operation"]["order"] = json!(2);
        p["operation"]["run_id"] = json!("44444444-4444-4444-8444-444444444444");
        send(&mut store, &p, now).unwrap();
        assert_eq!(semantics(&store, now)[0]["state"], "running");
        let old = capture();
        p["sequence"] = json!(5);
        p["operation"] = old["operation"].clone();
        assert!(send(&mut store, &p, now + Duration::from_secs(31)).is_err());
        p["sequence"] = json!(6);
        p["operation"]["instance_id"] = json!("55555555-5555-4555-8555-555555555555");
        send(&mut store, &p, now + Duration::from_secs(31)).unwrap();
        p["sequence"] = json!(7);
        p["operation"] = old["operation"].clone();
        assert!(send(&mut store, &p, now + Duration::from_secs(31)).is_err());
        p["sequence"] = json!(8);
        p["operation"]["instance_id"] = json!("55555555-5555-4555-8555-555555555555");
        p["operation"]["run_id"] = json!("66666666-6666-4666-8666-666666666666");
        assert!(send(&mut store, &p, now + Duration::from_secs(31)).is_err());
    }

    #[test]
    fn atomic_waits_revalidate_occurrences_and_resolve() {
        let now = Instant::now();
        let mut store = NativeStore::default();
        let mut p = capture();
        p["pending"] = json!([
            {"kind":"question","request_id":"q","occurrence_id":"77777777-7777-4777-8777-777777777777"},
            {"kind":"permission","request_id":"p","occurrence_id":"88888888-8888-4888-8888-888888888888"}]);
        send(&mut store, &p, now).unwrap();
        assert_eq!(
            semantics(&store, now)[0]["reason"],
            "Input and approval required"
        );
        let key = (
            p["instance_id"].as_str().unwrap().to_owned(),
            "ses_example".to_owned(),
        );
        for pending in store
            .observations
            .get_mut(&key)
            .unwrap()
            .pending
            .values_mut()
        {
            pending.acknowledged = true;
        }
        p["sequence"] = json!(2);
        p["operation"] = Value::Null;
        send(&mut store, &p, now + Duration::from_secs(31)).unwrap();
        assert!(
            store.observations[&key]
                .pending
                .values()
                .all(|p| p.acknowledged)
        );
        assert_eq!(
            semantics(&store, now + Duration::from_secs(31))[0]["state"],
            "attention"
        );
        p["sequence"] = json!(3);
        p["pending"][0]["occurrence_id"] = json!("99999999-9999-4999-8999-999999999999");
        send(&mut store, &p, now + Duration::from_secs(32)).unwrap();
        assert!(!store.observations[&key].pending[&("question".into(), "q".into())].acknowledged);
        let mut duplicate = p.clone();
        duplicate["pending"] = json!([p["pending"][0], p["pending"][0]]);
        assert!(params(&duplicate, true).is_err());
        p["sequence"] = json!(4);
        p["pending"] = json!([]);
        send(&mut store, &p, now + Duration::from_secs(33)).unwrap();
        assert!(store.observations[&key].pending.is_empty());
        assert!(
            semantics(&store, now + Duration::from_secs(33))
                .as_array()
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn fresh_null_idle_recovers_after_expiry_without_releasing_execution_fences() {
        let now = Instant::now();
        let mut store = NativeStore::default();
        let mut p = capture();
        p["operation"]["order"] = json!(2);
        send(&mut store, &p, now).unwrap();
        let key = (
            p["instance_id"].as_str().unwrap().to_owned(),
            "ses_example".to_owned(),
        );
        let deadline = store.observations[&key].execution.settlement_end;
        assert_eq!(
            store.projection(legacy(), now + Duration::from_secs(29))["observations"][0]["reported_state"],
            "unknown"
        );
        let operation = p["operation"].clone();
        p["operation"] = Value::Null;
        for (sequence, seconds) in [(2, 31), (3, 61), (4, 91)] {
            p["sequence"] = json!(sequence);
            let at = now + Duration::from_secs(seconds);
            send(&mut store, &p, at).unwrap();
            assert_eq!(
                store.projection(legacy(), at)["observations"][0]["reported_state"],
                "idle"
            );
            assert!(semantics(&store, at).as_array().unwrap().is_empty());
            let execution = &store.observations[&key].execution;
            assert_eq!(execution.settlement_end, deadline);
            assert_eq!(
                execution.instance.as_deref(),
                operation["instance_id"].as_str()
            );
            assert_eq!(execution.order, 2);
            assert_eq!(execution.run, operation["run_id"].as_str().unwrap());
            assert!(execution.settled);
        }
        // Higher transport sequences do not release native ownership fences.
        p["operation"] = operation;
        p["operation"]["order"] = json!(1);
        p["sequence"] = json!(5);
        assert_eq!(
            send(&mut store, &p, now + Duration::from_secs(92))
                .unwrap_err()
                .code(),
            "agent_stale_execution"
        );
        p["operation"]["order"] = json!(2);
        p["operation"]["state"] = json!("running");
        p["operation"]["reason"] = json!("run_started");
        p["sequence"] = json!(6);
        assert_eq!(
            send(&mut store, &p, now + Duration::from_secs(93))
                .unwrap_err()
                .code(),
            "agent_stale_execution"
        );
        p["operation"]["state"] = json!("succeeded");
        p["operation"]["reason"] = json!("response_completed");
        p["operation"]["run_id"] = json!("44444444-4444-4444-8444-444444444444");
        p["sequence"] = json!(7);
        assert!(send(&mut store, &p, now + Duration::from_secs(94)).is_err());
        assert!(
            semantics(&store, now + Duration::from_secs(94))
                .as_array()
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn fresh_v1_idle_recovers_after_expiry_without_renewing_result() {
        let now = Instant::now();
        let mut store = NativeStore::default();
        let p = capture();
        send(&mut store, &p, now).unwrap();
        let mut idle = json!({"instance_id":p["instance_id"],"session_id":p["session_id"],
            "sequence":2,"event":"session.status","status":"idle"});
        for (sequence, seconds) in [(2, 31), (3, 45)] {
            idle["sequence"] = json!(sequence);
            let at = now + Duration::from_secs(seconds);
            store.report(&idle, at).unwrap();
            assert_eq!(
                store.projection(legacy(), at)["observations"][0]["reported_state"],
                "idle"
            );
            assert!(semantics(&store, at).as_array().unwrap().is_empty());
        }
        let mut delayed = p;
        delayed["sequence"] = json!(4);
        send(&mut store, &delayed, now + Duration::from_secs(46)).unwrap();
        assert!(
            semantics(&store, now + Duration::from_secs(46))
                .as_array()
                .unwrap()
                .is_empty()
        );
        delayed["sequence"] = json!(5);
        delayed["operation"]["state"] = json!("running");
        delayed["operation"]["reason"] = json!("run_started");
        assert!(send(&mut store, &delayed, now + Duration::from_secs(47)).is_err());
    }

    #[test]
    fn null_busy_or_retry_suppresses_terminal_results_without_later_resurrection() {
        let now = Instant::now();
        for activity in ["busy", "retry"] {
            let mut store = NativeStore::default();
            let mut p = capture();
            send(&mut store, &p, now).unwrap();
            let operation = p["operation"].clone();
            p["sequence"] = json!(2);
            p["activity"] = json!(activity);
            p["operation"] = Value::Null;
            send(&mut store, &p, now + Duration::from_secs(1)).unwrap();
            assert_eq!(
                store.projection(legacy(), now + Duration::from_secs(1))["observations"][0]["reported_state"],
                "working"
            );
            assert!(
                semantics(&store, now + Duration::from_secs(1))
                    .as_array()
                    .unwrap()
                    .is_empty()
            );
            p["sequence"] = json!(3);
            p["activity"] = json!("idle");
            p["operation"] = operation;
            send(&mut store, &p, now + Duration::from_secs(2)).unwrap();
            assert!(
                semantics(&store, now + Duration::from_secs(2))
                    .as_array()
                    .unwrap()
                    .is_empty()
            );
            assert_eq!(
                store.projection(legacy(), now + Duration::from_secs(2))["observations"][0]["reported_state"],
                "idle"
            );
            p["sequence"] = json!(4);
            p["operation"]["order"] = json!(2);
            p["operation"]["run_id"] = json!("44444444-4444-4444-8444-444444444444");
            send(&mut store, &p, now + Duration::from_secs(3)).unwrap();
            assert_eq!(
                semantics(&store, now + Duration::from_secs(3))[0]["state"],
                "success"
            );
        }
    }

    #[test]
    fn explicit_terminal_survives_residual_busy_or_retry_with_original_age_budget() {
        let now = Instant::now();
        for activity in ["busy", "retry"] {
            for (state, reason, expected) in [
                ("succeeded", "response_completed", "success"),
                ("failed", "response_truncated", "error"),
            ] {
                let mut store = NativeStore::default();
                let mut p = capture();
                p["activity"] = json!("busy");
                p["operation"]["state"] = json!("running");
                p["operation"]["reason"] = json!("run_started");
                send(&mut store, &p, now).unwrap();
                assert_eq!(semantics(&store, now)[0]["state"], "running");

                p["sequence"] = json!(2);
                p["activity"] = json!(activity);
                p["operation"]["state"] = json!(state);
                p["operation"]["reason"] = json!(reason);
                p["operation"]["age_ms"] = json!(26_000);
                send(&mut store, &p, now + Duration::from_secs(1)).unwrap();
                assert_eq!(
                    semantics(&store, now + Duration::from_secs(1))[0]["state"],
                    expected
                );

                p["sequence"] = json!(3);
                p["activity"] = json!("idle");
                p["operation"]["age_ms"] = json!(27_000);
                send(&mut store, &p, now + Duration::from_secs(2)).unwrap();
                assert_eq!(
                    semantics(&store, now + Duration::from_secs(2))[0]["state"],
                    expected
                );

                // Even a later sample with an incorrect younger age cannot renew
                // the first terminal deadline: t1 + 30000 - 26000 - 1900.
                p["sequence"] = json!(4);
                p["operation"]["age_ms"] = json!(0);
                send(&mut store, &p, now + Duration::from_secs(3)).unwrap();
                let key = (
                    p["instance_id"].as_str().unwrap().to_owned(),
                    "ses_example".to_owned(),
                );
                assert_eq!(
                    store.observations[&key].execution.settlement_end,
                    Some(now + Duration::from_millis(3100))
                );
                assert_eq!(
                    semantics(&store, now + Duration::from_millis(3099))[0]["state"],
                    expected
                );
                assert!(
                    semantics(&store, now + Duration::from_millis(3100))
                        .as_array()
                        .unwrap()
                        .is_empty()
                );

                p["sequence"] = json!(5);
                p["activity"] = json!("busy");
                p["operation"]["order"] = json!(2);
                p["operation"]["run_id"] = json!("44444444-4444-4444-8444-444444444444");
                p["operation"]["state"] = json!("running");
                p["operation"]["reason"] = json!("run_started");
                send(&mut store, &p, now + Duration::from_secs(4)).unwrap();
                assert_eq!(
                    semantics(&store, now + Duration::from_secs(4))[0]["state"],
                    "running"
                );
            }
        }
    }

    #[test]
    fn retired_execution_capacity_fails_closed_without_evicting_fences() {
        let now = Instant::now();
        let mut store = NativeStore::default();
        let mut p = capture();
        for index in 0..=128 {
            p["sequence"] = json!(index + 1);
            p["operation"]["instance_id"] = json!(format!("22222222-2222-4222-8222-{index:012x}"));
            send(&mut store, &p, now).unwrap();
        }
        p["sequence"] = json!(130);
        p["operation"]["instance_id"] = json!("aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa");
        assert_eq!(
            send(&mut store, &p, now).unwrap_err().code(),
            "agent_capacity"
        );
        assert!(semantics(&store, now).as_array().unwrap().is_empty());
        p["sequence"] = json!(131);
        p["operation"]["instance_id"] = json!("22222222-2222-4222-8222-000000000000");
        assert!(send(&mut store, &p, now).is_err());
        assert!(semantics(&store, now).as_array().unwrap().is_empty());
    }

    #[test]
    fn v1_idle_preserves_result_busy_clears_and_delete_is_final() {
        let now = Instant::now();
        let mut store = NativeStore::default();
        let p = capture();
        send(&mut store, &p, now).unwrap();
        let mut v1 = json!({"instance_id":p["instance_id"],"session_id":p["session_id"],
            "sequence":2,"event":"session.status","status":"idle"});
        store.report(&v1, now).unwrap();
        assert_eq!(semantics(&store, now)[0]["state"], "success");
        v1["sequence"] = json!(3);
        v1["status"] = json!("busy");
        store.report(&v1, now).unwrap();
        assert!(semantics(&store, now).as_array().unwrap().is_empty());
        v1.as_object_mut().unwrap().remove("status");
        v1["event"] = json!("session.deleted");
        v1["sequence"] = json!(4);
        store.report(&v1, now).unwrap();
        let mut p = p;
        p["sequence"] = json!(5);
        assert!(send(&mut store, &p, now).is_err());
    }
}
