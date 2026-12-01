use super::{codec::*, wire};
use crate::{Result, error::require};
use serde_json::{Value, json};
use std::collections::BTreeMap;

pub(super) const LOCAL: &str = "coven.coordination.v1";
#[derive(Clone, Default)]
pub(super) struct State {
    pub authority: Value,
    pub binding: Value,
    pub runs: BTreeMap<String, Run>,
    pub assignments: BTreeMap<String, Assignment>,
}
#[derive(Clone)]
pub(super) struct Run {
    pub declaration: Value,
    pub exclusions: BTreeMap<String, Value>,
    pub consumed: BTreeMap<String, Value>,
}
#[derive(Clone)]
pub(super) struct Assignment {
    pub declaration: Value,
    pub revision: u64,
    pub attempts: BTreeMap<String, Attempt>,
    pub current: Option<String>,
    pub decisions: Vec<Value>,
}
#[derive(Clone)]
pub(super) struct Attempt {
    pub revision: u64,
    pub previous: Value,
    pub reservation: Option<Value>,
    pub admission: Option<Value>,
    pub cancellation: Option<Value>,
    pub observation: Option<Value>,
    pub seal: Option<Value>,
    pub claim: Option<Value>,
    pub unknown: Option<Value>,
    pub composition_binding: Option<String>,
}
impl Attempt {
    fn receipt_floor(&self) -> Option<u64> {
        [&self.reservation, &self.admission, &self.cancellation]
            .into_iter()
            .filter_map(|p| {
                p.as_ref()
                    .and_then(|p| p["receipt"]["authority_revision"].as_u64())
            })
            .max()
    }
    pub(super) fn observation_covers_receipts(&self, o: &Value) -> bool {
        self.receipt_floor().is_none_or(|floor| {
            o["authority_revision"]
                .as_u64()
                .is_some_and(|rev| rev >= floor)
        }) && o["admission_ref"] == successful_ref(self.admission.as_ref(), "admitted")
            && o["cancellation_ref"]
                == successful_ref(self.cancellation.as_ref(), "cancel_acknowledged")
    }
    fn usable_reservation(&self) -> bool {
        self.reservation
            .as_ref()
            .is_some_and(|r| r["receipt"]["outcome"] == "reserved")
            && self.selection_open()
            && self.observation.as_ref().is_none_or(|o| {
                self.observation_covers_receipts(o) && o["local_termination"] == "not_observed"
            })
    }
    fn retry_safe(&self) -> bool {
        self.terminal()
            || (self.unknown.is_none()
                && self.admission.is_none()
                && self.cancellation.is_none()
                && self.observation.is_none()
                && self.seal.is_none()
                && self.reservation.as_ref().is_some_and(|r| {
                    r["receipt"]["outcome"] == "rejected"
                        && r["receipt"]["facts"]["reservation_ref"].is_null()
                        && r["receipt"]["facts"]["execution_id"].is_null()
                        && r["receipt"]["facts"]["execution_authorized"] == false
                }))
    }
    fn selection_open(&self) -> bool {
        self.admission.is_none()
            && self.cancellation.is_none()
            && self.unknown.is_none()
            && self.seal.is_none()
            && self
                .observation
                .as_ref()
                .is_none_or(|o| o["state"] == "reserved" && o["execution_id"].is_null())
    }
    fn terminal(&self) -> bool {
        self.unknown.is_none()
            && self.observation.as_ref().is_some_and(|o| {
                self.observation_covers_receipts(o)
                    && matches!(
                        o["state"].as_str(),
                        Some("result_available" | "failed" | "terminated")
                    )
                    && matches!(
                        o["local_termination"].as_str(),
                        Some("observed" | "observed_no_execution")
                    )
            })
    }
}
impl Assignment {
    fn usable_reservation(&self) -> bool {
        self.attempt()
            .is_some_and(|a| a.revision == self.revision && a.usable_reservation())
    }
    fn fresh(&self, run: &Run, now: u64, max_age: u64) -> bool {
        self.attempt()
            .and_then(|at| at.observation.as_ref())
            .and_then(|o| o["observed_at_unix_ms"].as_u64())
            .is_some_and(|t| {
                t <= now
                    && now - t <= max_age.min(run.declaration["freshness_ms"].as_u64().unwrap())
            })
    }
    fn evidence_time(&self) -> Option<u64> {
        self.attempt()?.observation.as_ref()?["observed_at_unix_ms"].as_u64()
    }
    fn latest_verification(&self, payload: &Value) -> Option<&Value> {
        self.decisions.iter().rev().find(|d| {
            d["operation"] == "verify"
                && d["payload"]["assignment_revision"] == payload["assignment_revision"]
                && d["payload"]["result_ref"] == payload["result_ref"]
        })
    }
    pub(super) fn decision_applicable(&self, d: &Value, now: u64, max_age: u64) -> bool {
        if !decision_current(d, now, max_age) {
            return false;
        }
        if d["operation"] == "human_decision" && d["payload"]["decision"] == "accept" {
            return self.latest_verification(&d["payload"]).is_some_and(|pass| {
                pass["payload"]["decision"] == "pass"
                    && pass["decision_ref"] == d["supporting_verification_ref"]
                    && decision_current(pass, now, max_age)
            });
        }
        true
    }
    fn contribution_rejected(&self) -> bool {
        let candidate = self.candidate();
        ["verify", "human_decision"].iter().any(|op| {
            self.decisions
                .iter()
                .rev()
                .find(|d| {
                    d["operation"] == *op
                        && d["payload"]["assignment_revision"] == self.revision
                        && candidate.as_ref() == Some(&d["payload"]["result_ref"])
                })
                .is_some_and(|d| {
                    matches!(
                        d["payload"]["decision"].as_str(),
                        Some("fail" | "reject" | "deferred")
                    )
                })
        })
    }
    pub fn attempt(&self) -> Option<&Attempt> {
        self.current.as_ref().and_then(|id| self.attempts.get(id))
    }
    pub fn candidate(&self) -> Option<Value> {
        let a = self.attempt()?;
        if a.revision != self.revision
            || !a.terminal()
            || a.observation.as_ref()?["state"] != "result_available"
        {
            return None;
        }
        let s = a.seal.as_ref()?;
        if s["terminal_cause"] != "completed" {
            return None;
        }
        wire::seal_ref(s).ok()
    }
}

/// Schema validation is separate from semantic rejection. Malformed input never
/// acquires a lock, creates a directory, or gets a request-key binding.
pub(super) fn schema(v: &Value) -> Result<()> {
    fields(
        v,
        "contract authority_id request_id expected_revision at_unix_ms operation payload",
    )?;
    require(v["contract"] == LOCAL, "coordination_local_version")?;
    id(&v["authority_id"])?;
    id(&v["request_id"])?;
    uint(&v["expected_revision"])?;
    uint(&v["at_unix_ms"])?;
    let p = &v["payload"];
    match text(&v["operation"])? {
        "initialize" => {
            fields(p, "workspace_id epoch_id")?;
            for k in ["workspace_id", "epoch_id"] {
                let s = text(&p[k])?;
                require(
                    s.len() == 32
                        && s.bytes()
                            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
                    "coordination_ledger_identity",
                )?;
            }
        }
        "create_run" => {
            fields(
                p,
                "run_id owner epic_ref planning_ref composer_assignment_id required_contributions freshness_ms",
            )?;
            require(
                uint(&p["freshness_ms"])? > 0,
                "coordination_freshness_required",
            )?;
            for k in ["run_id", "owner", "composer_assignment_id"] {
                id(&p[k])?;
            }
            for k in ["epic_ref", "planning_ref"] {
                exact_ref(&p[k])?;
            }
            sorted_ids(&p["required_contributions"])?;
            require(
                !list(&p["required_contributions"])?.contains(&p["composer_assignment_id"]),
                "coordination_composer_is_dedicated",
            )?;
        }
        "assign" => {
            fields(
                p,
                "run_id assignment_id purpose owner ticket_ref ticket_revision scope_ref context_ref inputs_ref",
            )?;
            for k in ["run_id", "assignment_id", "owner"] {
                id(&p[k])?;
            }
            choice(&p["purpose"], "investigate contribute compose verify")?;
            for k in ["ticket_ref", "scope_ref", "context_ref", "inputs_ref"] {
                exact_ref(&p[k])?;
            }
            uint(&p["ticket_revision"])?;
        }
        "revise" => {
            fields(
                p,
                "assignment_id ticket_ref ticket_revision scope_ref context_ref inputs_ref",
            )?;
            id(&p["assignment_id"])?;
            uint(&p["ticket_revision"])?;
            for k in ["ticket_ref", "scope_ref", "context_ref", "inputs_ref"] {
                exact_ref(&p[k])?;
            }
        }
        "begin_attempt" => {
            fields(p, "assignment_id attempt_id previous_attempt_id")?;
            id(&p["assignment_id"])?;
            id(&p["attempt_id"])?;
            if !p["previous_attempt_id"].is_null() {
                id(&p["previous_attempt_id"])?;
            }
        }
        "record_reservation" | "record_admission" | "record_cancel" => {
            fields(p, "assignment_id attempt_id request receipt")?;
            id(&p["assignment_id"])?;
            id(&p["attempt_id"])?;
            wire::pair(&p["request"], &p["receipt"])?;
            let op = match text(&v["operation"])? {
                "record_reservation" => "reserve",
                "record_admission" => "admit",
                _ => "cancel",
            };
            require(
                p["request"]["operation"] == op,
                "coordination_record_operation",
            )?;
        }
        "record_observation" => {
            fields(p, "assignment_id attempt_id observation")?;
            id(&p["assignment_id"])?;
            id(&p["attempt_id"])?;
            // Result/seal binding is checked in the reducer against retained bytes.
            // Here validate with no result ref only; full validation follows below.
            let mut o = p["observation"].clone();
            if !o["result_ref"].is_null() {
                exact_ref(&o["result_ref"])?;
                o["result_ref"] = Value::Null;
                if o["state"] == "result_available" {
                    o["state"] = json!("terminated");
                }
            }
            wire::observation(&o, None)?;
        }
        "record_result" => {
            fields(
                p,
                "assignment_id attempt_id seal result_utf8 transcript_utf8",
            )?;
            id(&p["assignment_id"])?;
            id(&p["attempt_id"])?;
            wire::seal(&p["seal"])?;
            for (field, artifact) in [("result_utf8", "result"), ("transcript_utf8", "transcript")]
            {
                let raw = text(&p[field])?.as_bytes();
                require(
                    p["seal"][artifact]["bytes"] == raw.len()
                        && p["seal"][artifact]["sha256"] == bytes_hash(raw),
                    "coordination_artifact_hash",
                )?;
            }
        }
        "worker_result" => {
            fields(p, "assignment_id attempt_id result_ref summary")?;
            id(&p["assignment_id"])?;
            id(&p["attempt_id"])?;
            exact_ref(&p["result_ref"])?;
            require(
                text(&p["summary"])?.len() <= 65536,
                "coordination_summary_limit",
            )?;
        }
        "mark_unknown" => {
            fields(p, "assignment_id attempt_id reason")?;
            id(&p["assignment_id"])?;
            id(&p["attempt_id"])?;
            require(
                !text(&p["reason"])?.is_empty(),
                "coordination_reason_required",
            )?;
        }
        "consume" => {
            fields(p, "run_id assignment_id assignment_revision result_ref")?;
            id(&p["run_id"])?;
            id(&p["assignment_id"])?;
            uint(&p["assignment_revision"])?;
            exact_ref(&p["result_ref"])?;
        }
        "exclude" => {
            fields(p, "run_id assignment_id reason")?;
            id(&p["run_id"])?;
            id(&p["assignment_id"])?;
            require(
                !text(&p["reason"])?.is_empty(),
                "coordination_reason_required",
            )?;
        }
        "verify" | "human_decision" => {
            fields(
                p,
                "assignment_id assignment_revision result_ref decision evidence_ref",
            )?;
            id(&p["assignment_id"])?;
            uint(&p["assignment_revision"])?;
            exact_ref(&p["result_ref"])?;
            exact_ref(&p["evidence_ref"])?;
            choice(
                &p["decision"],
                if v["operation"] == "verify" {
                    "pass fail deferred"
                } else {
                    "accept reject deferred"
                },
            )?;
        }
        _ => return Err(crate::Error("coordination_local_operation")),
    }
    Ok(())
}

impl State {
    pub fn composition(&self, run: &Run, now: u64) -> (bool, Vec<String>) {
        self.composition_with_age(run, now, u64::MAX)
    }
    pub(super) fn composition_with_age(
        &self,
        run: &Run,
        now: u64,
        max_age: u64,
    ) -> (bool, Vec<String>) {
        let mut blocked = Vec::new();
        let composer = self
            .assignments
            .get(run.declaration["composer_assignment_id"].as_str().unwrap());
        if !composer.is_some_and(Assignment::usable_reservation) {
            blocked.push("composer_reservation_unusable".into());
        }
        blocked.extend(self.contribution_blockers(run, now, max_age));
        (blocked.is_empty(), blocked)
    }

    // Completed composers do not need unspent reserved capacity. They do need
    // the same still-current/fresh selected contributions they actually consumed.
    fn contribution_blockers(&self, run: &Run, now: u64, max_age: u64) -> Vec<String> {
        let mut blocked = Vec::new();
        for item in run.declaration["required_contributions"]
            .as_array()
            .unwrap()
        {
            let key = item.as_str().unwrap();
            if run.exclusions.contains_key(key) {
                continue;
            }
            let valid = self.assignments.get(key).is_some_and(|a| {
                !a.contribution_rejected()
                    && a.candidate().is_some_and(|c| {
                        run.consumed.get(key).is_some_and(|x| {
                            x["result_ref"] == c && x["assignment_revision"] == a.revision
                        })
                    })
                    && a.fresh(run, now, max_age)
            });
            if !valid {
                blocked.push(format!("required_contribution:{key}"));
            }
        }
        blocked
    }

    pub fn candidate(&self, key: &str, now: u64) -> Option<Value> {
        self.candidate_with_age(key, now, u64::MAX)
    }
    pub(super) fn candidate_with_age(&self, key: &str, now: u64, max_age: u64) -> Option<Value> {
        let a = self.assignments.get(key)?;
        let candidate = a.candidate()?;
        let run = self.runs.get(a.declaration["run_id"].as_str()?)?;
        if !a.fresh(run, now, max_age) {
            return None;
        }
        if a.declaration["purpose"] == "compose"
            && (!self.contribution_blockers(run, now, max_age).is_empty()
                || a.attempt()?.composition_binding.as_ref()
                    != Some(&composition_binding(run).ok()?))
        {
            return None;
        }
        Some(candidate)
    }

    fn decision_evidence_time(&self, assignment: &Assignment, run: &Run) -> Option<u64> {
        let mut observed_at = assignment.evidence_time()?;
        if assignment.declaration["purpose"] == "compose" {
            for key in run.declaration["required_contributions"].as_array()? {
                let key = key.as_str()?;
                if !run.exclusions.contains_key(key) {
                    observed_at = observed_at.min(self.assignments.get(key)?.evidence_time()?);
                }
            }
        }
        Some(observed_at)
    }

    pub fn reduce(&mut self, v: &Value, operator: &str) -> Result<()> {
        let p = &v["payload"];
        let op = text(&v["operation"])?;
        let now = uint(&v["at_unix_ms"])?;
        if op == "initialize" {
            require(self.authority.is_null(), "coordination_already_initialized")?;
            self.authority = v["authority_id"].clone();
            self.binding = p.clone();
            return Ok(());
        }
        require(
            self.authority == v["authority_id"],
            "coordination_foreign_authority",
        )?;
        match op {
            "create_run" => {
                let key = id(&p["run_id"])?;
                require(!self.runs.contains_key(key), "coordination_duplicate_run")?;
                self.runs.insert(
                    key.into(),
                    Run {
                        declaration: p.clone(),
                        exclusions: BTreeMap::new(),
                        consumed: BTreeMap::new(),
                    },
                );
            }
            "assign" => {
                let key = id(&p["assignment_id"])?;
                require(
                    !self.assignments.contains_key(key),
                    "coordination_duplicate_assignment",
                )?;
                let run = self
                    .runs
                    .get(id(&p["run_id"])?)
                    .ok_or(crate::Error("coordination_run_missing"))?;
                require(
                    (p["assignment_id"] == run.declaration["composer_assignment_id"])
                        == (p["purpose"] == "compose"),
                    "coordination_composer_binding",
                )?;
                if run.declaration["required_contributions"]
                    .as_array()
                    .unwrap()
                    .contains(&p["assignment_id"])
                {
                    require(
                        p["purpose"] == "contribute",
                        "coordination_required_purpose",
                    )?;
                }
                self.assignments.insert(
                    key.into(),
                    Assignment {
                        declaration: p.clone(),
                        revision: 1,
                        attempts: BTreeMap::new(),
                        current: None,
                        decisions: Vec::new(),
                    },
                );
            }
            "exclude" => {
                let run = self
                    .runs
                    .get_mut(id(&p["run_id"])?)
                    .ok_or(crate::Error("coordination_run_missing"))?;
                require(
                    run.declaration["owner"] == operator
                        && run.declaration["required_contributions"]
                            .as_array()
                            .unwrap()
                            .contains(&p["assignment_id"]),
                    "coordination_exclusion_owner_or_scope",
                )?;
                run.exclusions
                    .insert(id(&p["assignment_id"])?.into(), p.clone());
            }
            "consume" => {
                let a = self
                    .assignments
                    .get(id(&p["assignment_id"])?)
                    .ok_or(crate::Error("coordination_assignment_missing"))?;
                require(
                    a.declaration["run_id"] == p["run_id"]
                        && p["assignment_revision"] == a.revision
                        && self.candidate(id(&p["assignment_id"])?, now)
                            == Some(p["result_ref"].clone()),
                    "coordination_consumption_binding",
                )?;
                let run = self
                    .runs
                    .get_mut(id(&p["run_id"])?)
                    .ok_or(crate::Error("coordination_run_missing"))?;
                require(
                    run.declaration["required_contributions"]
                        .as_array()
                        .unwrap()
                        .contains(&p["assignment_id"]),
                    "coordination_not_required_contribution",
                )?;
                run.consumed
                    .insert(id(&p["assignment_id"])?.into(), p.clone());
            }
            _ => {
                let key = id(&p["assignment_id"])?;
                let a = self
                    .assignments
                    .get(key)
                    .ok_or(crate::Error("coordination_assignment_missing"))?;
                let run = self
                    .runs
                    .get(id(&a.declaration["run_id"])?)
                    .ok_or(crate::Error("coordination_run_missing"))?;
                if op == "begin_attempt" && a.declaration["purpose"] == "contribute" {
                    let composer = self
                        .assignments
                        .get(id(&run.declaration["composer_assignment_id"])?);
                    require(
                        composer.is_some_and(Assignment::usable_reservation),
                        "coordination_reserve_composer_before_fanout",
                    )?;
                }
                if op == "record_admission" && p["receipt"]["outcome"] == "admitted" {
                    require(
                        !a.attempt()
                            .and_then(|at| at.observation.as_ref())
                            .is_some_and(|o| {
                                matches!(
                                    o["state"].as_str(),
                                    Some("failed" | "terminated" | "result_available")
                                ) && o["local_termination"] == "observed_no_execution"
                            }),
                        "coordination_admission_after_no_execution",
                    )?;
                }
                if op == "record_admission"
                    && p["receipt"]["outcome"] == "admitted"
                    && a.declaration["purpose"] == "compose"
                    && a.attempt().is_none_or(|at| at.admission.is_none())
                {
                    require(
                        self.composition(run, now).0,
                        "coordination_composition_blocked",
                    )?;
                }
                if op == "record_reservation" && p["receipt"]["outcome"] == "reserved" {
                    let facts = &p["receipt"]["facts"];
                    for assignment in self.assignments.values() {
                        for attempt in assignment.attempts.values() {
                            if let Some(r) = &attempt.reservation {
                                if r["receipt"]["outcome"] == "reserved" {
                                    for k in
                                        ["reservation_id", "native_session_id", "native_task_id"]
                                    {
                                        require(
                                            facts[k] != r["receipt"]["facts"][k],
                                            "coordination_reservation_identity_reused",
                                        )?;
                                    }
                                }
                            }
                        }
                    }
                }
                let composition = if a.declaration["purpose"] == "compose" {
                    Some(composition_binding(run)?)
                } else {
                    None
                };
                let candidate = self.candidate(key, now);
                let decision_evidence_time = self.decision_evidence_time(a, run);
                let freshness_ms = run.declaration["freshness_ms"].as_u64().unwrap();
                let a = self.assignments.get_mut(key).unwrap();
                match op {
                    "revise" => {
                        require(
                            a.attempt()
                                .is_none_or(|at| at.retry_safe() || at.selection_open()),
                            "coordination_reconcile_before_rework",
                        )?;
                        let selection_open = a.attempt().is_some_and(Attempt::selection_open);
                        for k in [
                            "ticket_ref",
                            "ticket_revision",
                            "scope_ref",
                            "context_ref",
                            "inputs_ref",
                        ] {
                            a.declaration[k] = p[k].clone();
                        }
                        a.revision += 1;
                        // Reservation has no B or execution inputs. Keep its caller,
                        // native identity and capacity while final selection evolves.
                        if selection_open {
                            let current = a.current.as_ref().unwrap();
                            a.attempts.get_mut(current).unwrap().revision = a.revision;
                        }
                    }
                    "begin_attempt" => {
                        let attempt = id(&p["attempt_id"])?;
                        require(
                            !a.attempts.contains_key(attempt)
                                && p["previous_attempt_id"]
                                    == a.current.as_ref().map_or(Value::Null, |s| json!(s)),
                            "coordination_attempt_link",
                        )?;
                        require(
                            a.attempt().is_none_or(Attempt::retry_safe),
                            "coordination_reconcile_before_retry",
                        )?;
                        a.attempts.insert(
                            attempt.into(),
                            Attempt {
                                revision: a.revision,
                                previous: p["previous_attempt_id"].clone(),
                                reservation: None,
                                admission: None,
                                cancellation: None,
                                observation: None,
                                seal: None,
                                claim: None,
                                unknown: None,
                                composition_binding: None,
                            },
                        );
                        a.current = Some(attempt.into());
                    }
                    "verify" | "human_decision" => {
                        require(
                            p["assignment_revision"] == a.revision
                                && a.candidate() == Some(p["result_ref"].clone()),
                            "coordination_decision_binding",
                        )?;
                        let positive = matches!(p["decision"].as_str(), Some("pass" | "accept"));
                        let mut evidence_time = if positive {
                            decision_evidence_time
                        } else {
                            None
                        };
                        let mut expiry =
                            evidence_time.map(|t| (t + freshness_ms).min(9_007_199_254_740_991));
                        let mut supporting_ref = Value::Null;
                        if positive {
                            require(
                                candidate == Some(p["result_ref"].clone()),
                                "coordination_decision_freshness",
                            )?;
                        }
                        if op == "human_decision" && p["decision"] == "accept" {
                            let pass = a
                                .latest_verification(p)
                                .filter(|d| {
                                    d["payload"]["decision"] == "pass"
                                        && decision_current(d, now, u64::MAX)
                                })
                                .ok_or(crate::Error("coordination_verification_required"))?;
                            supporting_ref = pass["decision_ref"].clone();
                            expiry = expiry
                                .map(|t| t.min(pass["valid_until_unix_ms"].as_u64().unwrap()));
                            evidence_time = evidence_time.map(|t| {
                                t.min(pass["evidence_observed_at_unix_ms"].as_u64().unwrap())
                            });
                        }
                        let mut d = json!({"contract":LOCAL,"authority_id":v["authority_id"],"run_id":a.declaration["run_id"],"operation":op,"operator":operator,"payload":p,"at_unix_ms":now,"valid_until_unix_ms":expiry,"evidence_observed_at_unix_ms":evidence_time,"supporting_verification_ref":supporting_ref});
                        d["decision_ref"] = json!({"id":v["request_id"],"sha256":structured_hash("coordination",&d)?});
                        a.decisions.push(d);
                    }
                    _ => {
                        let attempt_id = id(&p["attempt_id"])?;
                        require(
                            a.current.as_deref() == Some(attempt_id),
                            "coordination_not_current_attempt",
                        )?;
                        let revision = a.revision;
                        let declaration = a.declaration.clone();
                        let at = a.attempts.get_mut(attempt_id).unwrap();
                        require(at.revision == revision, "coordination_attempt_inputs_stale")?;
                        let caller = json!({"authority_id":v["authority_id"],"run_id":declaration["run_id"],"assignment_id":key,"attempt_id":attempt_id});
                        match op {
                            "mark_unknown" => {
                                require(!at.terminal(), "coordination_terminal_immutable")?;
                                at.unknown = Some(p["reason"].clone());
                            }
                            "worker_result" => {
                                require(at.claim.is_none(), "coordination_claim_immutable")?;
                                at.claim = Some(p.clone());
                            }
                            "record_reservation" | "record_admission" | "record_cancel" => {
                                let req = &p["request"];
                                let rec = &p["receipt"];
                                require(req["caller"] == caller, "coordination_foreign_caller")?;
                                let slot = match op {
                                    "record_reservation" => &at.reservation,
                                    "record_admission" => &at.admission,
                                    _ => &at.cancellation,
                                };
                                require(slot.is_none(), "coordination_attempt_binding_conflict")?;
                                require(
                                    at.receipt_floor().is_none_or(|floor| {
                                        rec["authority_revision"]
                                            .as_u64()
                                            .is_some_and(|rev| rev > floor)
                                    }),
                                    "coordination_receipt_revision_regression",
                                )?;
                                if op == "record_reservation" {
                                    require(
                                        req["payload"]["purpose"] == declaration["purpose"],
                                        "coordination_purpose_binding",
                                    )?;
                                    if rec["outcome"] == "rejected" {
                                        require(
                                            rec["facts"]["reservation_ref"].is_null(),
                                            "coordination_rejected_reserve_binding",
                                        )?;
                                    }
                                } else {
                                    let r = at
                                        .reservation
                                        .as_ref()
                                        .ok_or(crate::Error("coordination_reservation_missing"))?;
                                    require(
                                        r["receipt"]["outcome"] == "reserved"
                                            && req["payload"]["reservation_ref"]
                                                == wire::receipt_ref(&r["receipt"])?,
                                        "coordination_reservation_binding",
                                    )?;
                                    if rec["outcome"] == "rejected"
                                        && !rec["facts"]["reservation_ref"].is_null()
                                    {
                                        require(
                                            rec["facts"]["reservation_ref"]
                                                == req["payload"]["reservation_ref"],
                                            "coordination_rejection_reservation_binding",
                                        )?;
                                    }
                                    if op == "record_admission" {
                                        if rec["outcome"] == "admitted" {
                                            require(
                                                at.cancellation.is_none(),
                                                "coordination_cancelled_reservation",
                                            )?;
                                        }
                                        require(
                                            req["payload"]["assignment_revision"] == revision
                                                && req["payload"]["context_sha256"]
                                                    == declaration["context_ref"]["sha256"]
                                                && req["payload"]["inputs_sha256"]
                                                    == declaration["inputs_ref"]["sha256"]
                                                && structured_hash(
                                                    "policy",
                                                    &req["payload"]["policy"],
                                                )? == declaration["scope_ref"]["sha256"],
                                            "coordination_final_input_binding",
                                        )?;
                                        if rec["outcome"] == "admitted" {
                                            for k in ["native_session_id", "native_task_id"] {
                                                require(
                                                    rec["facts"][k] == r["receipt"]["facts"][k],
                                                    "coordination_native_binding",
                                                )?;
                                            }
                                        }
                                    } else {
                                        let execution = at
                                            .admission
                                            .as_ref()
                                            .filter(|a| a["receipt"]["outcome"] == "admitted")
                                            .map_or(Value::Null, |a| {
                                                a["receipt"]["facts"]["execution_id"].clone()
                                            });
                                        require(
                                            req["payload"]["execution_id"] == execution,
                                            "coordination_cancel_execution",
                                        )?;
                                    }
                                }
                                match op {
                                    "record_reservation" => at.reservation = Some(p.clone()),
                                    "record_admission" => {
                                        at.admission = Some(p.clone());
                                        at.composition_binding = composition;
                                    }
                                    _ => at.cancellation = Some(p.clone()),
                                }
                            }
                            "record_result" => {
                                require(at.seal.is_none(), "coordination_seal_immutable")?;
                                let s = &p["seal"];
                                let admit = at
                                    .admission
                                    .as_ref()
                                    .ok_or(crate::Error("coordination_admission_missing"))?;
                                require(
                                    admit["receipt"]["outcome"] == "admitted"
                                        && s["caller"] == caller
                                        && s["admission_ref"]
                                            == wire::receipt_ref(&admit["receipt"])?
                                        && s["request_sha256"]
                                            == admit["receipt"]["request_sha256"],
                                    "coordination_seal_admission_binding",
                                )?;
                                for k in [
                                    "reservation_ref",
                                    "policy_sha256",
                                    "context_sha256",
                                    "inputs_sha256",
                                    "native_session_id",
                                    "native_task_id",
                                    "execution_id",
                                ] {
                                    require(
                                        s[k] == admit["receipt"]["facts"][k],
                                        "coordination_seal_binding",
                                    )?;
                                }
                                if let Some(o) = &at.observation {
                                    wire::terminal_seal_consistency(o, s)?;
                                }
                                at.seal = Some(s.clone());
                            }
                            "record_observation" => {
                                let o = &p["observation"];
                                wire::observation(o, at.seal.as_ref())?;
                                require(
                                    at.receipt_floor().is_none_or(|floor| {
                                        o["authority_revision"]
                                            .as_u64()
                                            .is_some_and(|rev| rev >= floor)
                                    }),
                                    "coordination_observation_receipt_floor",
                                )?;
                                let r = at
                                    .reservation
                                    .as_ref()
                                    .ok_or(crate::Error("coordination_reservation_missing"))?;
                                require(
                                    o["caller"] == caller
                                        && o["reservation_ref"]
                                            == wire::receipt_ref(&r["receipt"])?,
                                    "coordination_observation_binding",
                                )?;
                                for k in ["native_session_id", "native_task_id"] {
                                    require(
                                        o[k] == r["receipt"]["facts"][k],
                                        "coordination_observation_binding",
                                    )?;
                                }
                                let admit = at
                                    .admission
                                    .as_ref()
                                    .filter(|a| a["receipt"]["outcome"] == "admitted");
                                require(
                                    o["admission_ref"]
                                        == admit
                                            .map(wire_admission_ref)
                                            .transpose()?
                                            .unwrap_or(Value::Null)
                                        && o["execution_id"]
                                            == admit.map_or(Value::Null, |a| {
                                                a["receipt"]["facts"]["execution_id"].clone()
                                            }),
                                    "coordination_observation_admission",
                                )?;
                                let cancel = at
                                    .cancellation
                                    .as_ref()
                                    .filter(|a| a["receipt"]["outcome"] == "cancel_acknowledged");
                                require(
                                    o["cancellation_ref"]
                                        == cancel
                                            .map(wire_admission_ref)
                                            .transpose()?
                                            .unwrap_or(Value::Null),
                                    "coordination_observation_cancel",
                                )?;
                                if let Some(prior) = &at.observation {
                                    observation_successor(prior, o)?;
                                }
                                at.observation = Some(o.clone());
                                at.unknown = None;
                            }
                            _ => return Err(crate::Error("coordination_local_operation")),
                        }
                    }
                }
            }
        }
        Ok(())
    }
}
fn wire_admission_ref(v: &Value) -> Result<Value> {
    wire::receipt_ref(&v["receipt"])
}
fn successful_ref(pair: Option<&Value>, outcome: &str) -> Value {
    pair.filter(|p| p["receipt"]["outcome"] == outcome)
        .and_then(|p| wire::receipt_ref(&p["receipt"]).ok())
        .unwrap_or(Value::Null)
}

/// Decisions retain their original evidence horizon. A later terminal refresh
/// can restore candidate eligibility, but cannot renew an old positive decision.
fn decision_current(d: &Value, now: u64, max_age: u64) -> bool {
    d["at_unix_ms"].as_u64().is_some_and(|t| t <= now)
        && (!matches!(d["payload"]["decision"].as_str(), Some("pass" | "accept"))
            || (d["valid_until_unix_ms"].as_u64().is_some_and(|t| now <= t)
                && d["evidence_observed_at_unix_ms"]
                    .as_u64()
                    .is_some_and(|t| t <= now && now - t <= max_age)))
}

fn observation_successor(prior: &Value, next: &Value) -> Result<()> {
    let revision = uint(&next["authority_revision"])?;
    let prior_revision = uint(&prior["authority_revision"])?;
    require(
        revision >= prior_revision
            && uint(&next["observed_at_unix_ms"])? >= uint(&prior["observed_at_unix_ms"])?,
        "coordination_observation_regression",
    )?;
    if revision == prior_revision {
        let mut same_facts = prior.clone();
        same_facts["observed_at_unix_ms"] = next["observed_at_unix_ms"].clone();
        require(&same_facts == next, "coordination_observation_regression")?;
    }
    if prior["local_termination"] != "not_observed" {
        require(
            prior["local_termination"] == next["local_termination"],
            "coordination_terminal_immutable",
        )?;
    }
    if matches!(
        prior["state"].as_str(),
        Some("terminated" | "failed" | "result_available")
    ) {
        require(
            next["terminal_cause"] == prior["terminal_cause"]
                && (next["state"] == prior["state"] || next["state"] == "result_available"),
            "coordination_terminal_immutable",
        )?;
        for k in [
            "caller",
            "reservation_ref",
            "admission_ref",
            "native_session_id",
            "native_task_id",
            "execution_id",
        ] {
            require(prior[k] == next[k], "coordination_terminal_immutable")?;
        }
    }
    for k in ["result_ref", "cancellation_ref"] {
        if !prior[k].is_null() {
            require(prior[k] == next[k], "coordination_terminal_immutable")?;
        }
    }
    Ok(())
}
fn composition_binding(run: &Run) -> Result<String> {
    structured_hash(
        "coordination",
        &json!({"consumed":run.consumed,"exclusions":run.exclusions}),
    )
}
