//! Explicit, capability-gated decisions over causally imported native facts.
//! Live source validation is separate from deterministic journal replay.
use super::{reducer::State, trust::*, types::*, *};
use crate::native_delivery::{
    WireData,
    wire::{Caller, Contribution, Exclusion},
};
use serde_json::{Value, json};

pub(super) fn binding(state: &State, who: &Caller) -> Result<CandidateBinding, Reason> {
    let slot = state.slot(who)?;
    let seal = slot.facts.seal.as_ref().ok_or(Reason::NativeUnknown)?;
    Ok(CandidateBinding {
        caller: who.clone(),
        assignment_revision: slot.revision,
        seal_ref: serde_json::from_value(
            crate::coordination::wire::seal_ref(seal).map_err(|_| Reason::BindingMismatch)?,
        )
        .map_err(|_| Reason::BindingMismatch)?,
        result_artifact_ref: serde_json::from_value(
            json!({"id":seal["result"]["id"],"sha256":seal["result"]["sha256"]}),
        )
        .map_err(|_| Reason::BindingMismatch)?,
        source_manifest_ref: slot
            .selection
            .as_ref()
            .ok_or(Reason::SelectionPending)?
            .source_manifest_ref
            .clone(),
    })
}
fn current(state: &State, candidate: &CandidateBinding) -> Result<(), Reason> {
    if state
        .batch
        .as_ref()
        .is_none_or(|b| !b.pins.iter().any(|p| p.role.caller == candidate.caller))
        || binding(state, &candidate.caller)? != *candidate
    {
        return Err(Reason::BindingMismatch);
    }
    Ok(())
}
fn completed(state: &State, candidate: &CandidateBinding, now: u64) -> Result<(u64, u64), Reason> {
    current(state, candidate)?;
    let s = state.slot(&candidate.caller)?;
    let o = s.facts.observation.as_ref().ok_or(Reason::NativeUnknown)?;
    let seal = s.facts.seal.as_ref().ok_or(Reason::NativeUnknown)?;
    let observed = o["observed_at_unix_ms"]
        .as_u64()
        .ok_or(Reason::NativeUnknown)?;
    let until = observed.saturating_add(state.freshness).min(SAFE);
    if !s.terminal()
        || o["state"] != "result_available"
        || o["terminal_cause"] != "completed"
        || seal["terminal_cause"] != "completed"
        || now < observed
        || now > until
    {
        return Err(Reason::ReviewBlocked);
    }
    Ok((observed, until))
}
pub(super) fn latest<'a>(
    state: &'a State,
    candidate: &CandidateBinding,
    operation: &str,
) -> Option<&'a (ExactRef, DecisionRecord, Vec<SourceCheckData>)> {
    state
        .decisions
        .iter()
        .rev()
        .find(|(_, r, _)| r.operation == operation && r.payload["candidate"] == json!(candidate))
}
fn blocked(state: &State, candidate: &CandidateBinding) -> bool {
    latest(state, candidate, "verify").is_some_and(|(_, r, _)| r.payload["decision"] != "pass")
        || latest(state, candidate, "human_decision")
            .is_some_and(|(_, r, _)| r.payload["decision"] != "accept")
}
fn contribution_binding(c: &Contribution) -> CandidateBinding {
    CandidateBinding {
        caller: c.caller.clone(),
        assignment_revision: c.assignment_revision,
        seal_ref: c.seal_ref.clone(),
        result_artifact_ref: c.result_artifact_ref.clone(),
        source_manifest_ref: c.source_manifest_ref.clone(),
    }
}
fn support(state: &State, now: u64) -> Result<(Vec<SourceCheckData>, u64, u64), Reason> {
    let v = state
        .consumed_vector
        .as_ref()
        .ok_or(Reason::DependencyBlocked)?;
    if state.composition(&v.composer_caller, v.composer_revision)? != *v {
        return Err(Reason::DependencyBlocked);
    }
    let mut checks = vec![];
    let mut observed = SAFE;
    let mut until = SAFE;
    for c in &v.contributions {
        let b = contribution_binding(c);
        completed(state, &b, now)?;
        if blocked(state, &b) {
            return Err(Reason::ReviewBlocked);
        }
        let (_, record, original) = state
            .consumptions
            .iter()
            .find(|(r, _, _)| *r == c.consumption_ref)
            .ok_or(Reason::DependencyBlocked)?;
        if now < record.at_unix_ms || now > record.valid_until_unix_ms {
            return Err(Reason::ReviewBlocked);
        }
        observed = observed.min(record.evidence_observed_at_unix_ms);
        until = until.min(record.valid_until_unix_ms);
        checks.extend(original.clone());
    }
    Ok((checks, observed, until))
}
pub(super) fn verifier_context(
    state: &State,
    candidate: &CandidateBinding,
    context: &Value,
) -> Result<(), Reason> {
    let full = String::from_utf8(encode(candidate).map_err(|_| Reason::ReviewBlocked)?)
        .map_err(|_| Reason::ReviewBlocked)?;
    let v = state
        .consumed_vector
        .as_ref()
        .ok_or(Reason::DependencyBlocked)?;
    let mut attempts: Vec<_> = v
        .contributions
        .iter()
        .map(|c| c.caller.attempt_id.clone())
        .collect();
    attempts.push(candidate.caller.attempt_id.clone());
    attempts.sort();
    attempts.dedup();
    if !context["question"]
        .as_str()
        .is_some_and(|q| q.contains(&full))
        || context["candidate_ref"] != json!(candidate.result_artifact_ref)
        || context["independence"]["fresh_context"] != true
        || context["independence"]["producer_attempt_ids"] != json!(attempts)
        || ["criteria", "dependencies", "evidence"].iter().any(|kind| {
            !context["requirements"][kind]
                .as_array()
                .is_some_and(|a| !a.is_empty())
        })
    {
        return Err(Reason::ReviewBlocked);
    }
    Ok(())
}
fn vector(state: &State, candidate: &CandidateBinding, reference: &ExactRef) -> Result<(), Reason> {
    if state.candidate.as_ref() != Some(candidate) {
        return Err(Reason::BindingMismatch);
    }
    current(state, candidate)?;
    let v = state
        .consumed_vector
        .as_ref()
        .ok_or(Reason::DependencyBlocked)?;
    let selection = state
        .slot(&candidate.caller)?
        .selection
        .as_ref()
        .ok_or(Reason::SelectionPending)?;
    if v.composer_caller != candidate.caller
        || v.composer_revision != candidate.assignment_revision
        || selection.composition_vector_ref.as_ref() != Some(reference)
        || c_hash(
            crate::native_delivery::ReportingDomain::CompositionVector,
            v,
        )
        .map_err(|_| Reason::BindingMismatch)?
            != reference.sha256
    {
        return Err(Reason::BindingMismatch);
    }
    Ok(())
}
fn negative_vector(
    state: &State,
    candidate: &CandidateBinding,
    reference: &ExactRef,
) -> Result<(), Reason> {
    if state.candidate.as_ref() == Some(candidate) {
        return vector(state, candidate, reference);
    }
    // A negative assessment may explicitly bind a consumed input. It cannot
    // turn that input into the composed candidate or establish a positive gate.
    if state.pending_vectors.values().any(|v| {
        v.contributions
            .iter()
            .any(|c| contribution_binding(c) == *candidate)
            && state
                .slots
                .get(&v.composer_caller)
                .and_then(|s| s.selection.as_ref())
                .and_then(|s| s.composition_vector_ref.as_ref())
                == Some(reference)
            && c_hash(
                crate::native_delivery::ReportingDomain::CompositionVector,
                v,
            )
            .is_ok_and(|sha| sha == reference.sha256)
    }) {
        Ok(())
    } else {
        Err(Reason::BindingMismatch)
    }
}
fn sorted(mut checks: Vec<SourceCheckData>) -> Result<Vec<SourceCheckData>, Reason> {
    checks.sort_by(|a, b| a.caller.cmp(&b.caller));
    if checks.windows(2).any(|w| w[0].caller == w[1].caller) {
        return Err(Reason::BindingMismatch);
    }
    Ok(checks)
}
fn check_refs(checks: &[SourceCheckData]) -> crate::Result<Vec<ExactRef>> {
    let mut refs: Vec<_> = checks
        .iter()
        .map(|c| reference(Domain::SourceCheck, c))
        .collect::<crate::Result<_>>()?;
    refs.sort();
    require(refs.windows(2).all(|w| w[0] < w[1]), "semantic_checks")?;
    Ok(refs)
}
fn snapshot<'a>(
    state: &State,
    who: &Caller,
    checks: &'a [SourceCheckData],
    now: u64,
) -> Result<&'a SourceCheckData, Reason> {
    let s = state.slot(who)?;
    let c = checks
        .iter()
        .find(|c| c.caller == *who)
        .ok_or(Reason::SourceBlocked)?;
    if c.assignment_revision != s.revision
        || s.selection
            .as_ref()
            .is_none_or(|s| s.source_manifest_ref != c.source_manifest_ref)
        || !c.current(now, state.freshness)
        || c.valid_until_unix_ms.is_some_and(|t| {
            t > c
                .checked_at_unix_ms
                .saturating_add(state.freshness)
                .min(SAFE)
        })
    {
        return Err(Reason::SourceBlocked);
    }
    Ok(c)
}
fn horizon(
    state: &State,
    checks: &[SourceCheckData],
    now: u64,
    mut until: u64,
) -> Result<u64, Reason> {
    for c in checks {
        let c = snapshot(state, &c.caller, checks, now)?;
        until = until.min(c.valid_until_unix_ms.ok_or(Reason::SourceBlocked)?);
    }
    if now > until {
        return Err(Reason::ReviewBlocked);
    }
    Ok(until)
}
pub(super) fn fallback(r: &Request, operator: &ExactRef) -> crate::Result<StoredRecord> {
    let payload = match &r.control {
        Control::Consume(p) => serde_json::to_value(ConsumptionRecord {
            payload: p.clone(),
            operator_ref: operator.clone(),
            at_unix_ms: r.at_unix_ms,
            source_check_refs: vec![],
            evidence_observed_at_unix_ms: 0,
            valid_until_unix_ms: 0,
        })?,
        Control::Verify(_) | Control::HumanDecision(_) => serde_json::to_value(DecisionRecord {
            operation: r.operation().into(),
            payload: r.payload()?,
            operator_ref: operator.clone(),
            at_unix_ms: r.at_unix_ms,
            source_check_refs: vec![],
            evidence_observed_at_unix_ms: None,
            valid_until_unix_ms: None,
            supporting_verification_ref: match &r.control {
                Control::HumanDecision(p) => p.supporting_verification_ref.clone(),
                _ => None,
            },
        })?,
        Control::Exclude(_) => r.payload()?,
        _ => return Err(crate::Error("semantic_operation")),
    };
    Ok(StoredRecord {
        kind: r.operation().into(),
        payload,
        source_checks: vec![],
    })
}
pub(super) fn validate_record(r: &Request, record: &StoredRecord) -> crate::Result<()> {
    require(
        record.kind == r.operation() && record.source_checks.len() <= 4,
        "semantic_record",
    )?;
    for c in &record.source_checks {
        c.validate()?;
    }
    require(
        record
            .source_checks
            .windows(2)
            .all(|w| w[0].caller < w[1].caller),
        "semantic_checks",
    )?;
    let (operator, time, refs, observed, until) = match &r.control {
        Control::Consume(p) => {
            let v: ConsumptionRecord = serde_json::from_value(record.payload.clone())?;
            require(v.payload == *p, "semantic_payload")?;
            (
                v.operator_ref,
                v.at_unix_ms,
                v.source_check_refs,
                Some(v.evidence_observed_at_unix_ms),
                Some(v.valid_until_unix_ms),
            )
        }
        Control::Verify(_) | Control::HumanDecision(_) => {
            let v: DecisionRecord = serde_json::from_value(record.payload.clone())?;
            require(
                v.operation == r.operation() && v.payload == r.payload()?,
                "semantic_payload",
            )?;
            let expected = match &r.control {
                Control::HumanDecision(p) => p.supporting_verification_ref.clone(),
                _ => None,
            };
            require(
                v.supporting_verification_ref == expected,
                "semantic_support",
            )?;
            if !positive(&r.control) {
                require(
                    record.source_checks.is_empty()
                        && v.evidence_observed_at_unix_ms.is_none()
                        && v.valid_until_unix_ms.is_none(),
                    "semantic_negative",
                )?;
            }
            (
                v.operator_ref,
                v.at_unix_ms,
                v.source_check_refs,
                v.evidence_observed_at_unix_ms,
                v.valid_until_unix_ms,
            )
        }
        Control::Exclude(_) => {
            return require(
                record.payload == r.payload()? && record.source_checks.is_empty(),
                "semantic_exclude",
            );
        }
        _ => return Err(crate::Error("semantic_operation")),
    };
    operator.validate()?;
    require(
        time == r.at_unix_ms
            && refs == check_refs(&record.source_checks)?
            && observed.is_none_or(|t| t <= SAFE)
            && until.is_none_or(|t| t <= SAFE),
        "semantic_record",
    )
}
fn positive(c: &Control) -> bool {
    match c {
        Control::Consume(_) => true,
        Control::Verify(p) => p.decision == ReviewDecision::Pass,
        Control::HumanDecision(p) => p.decision == HumanDecision::Accept,
        _ => false,
    }
}
/// Original retained record windows only; no new approval from fresh sampling.
pub(super) fn controller_window(
    r: &Request,
    record: &StoredRecord,
    freshness: u64,
) -> Result<Option<(u64, u64)>, Reason> {
    validate_record(r, record).map_err(|_| Reason::BindingMismatch)?;
    if !positive(&r.control) {
        return Ok(None);
    } // Explicit authority interval still required.
    let (at, observed, mut through) = if matches!(r.control, Control::Consume(_)) {
        let v: ConsumptionRecord =
            serde_json::from_value(record.payload.clone()).map_err(|_| Reason::SchemaInvalid)?;
        (
            v.at_unix_ms,
            v.evidence_observed_at_unix_ms,
            v.valid_until_unix_ms,
        )
    } else {
        let v: DecisionRecord =
            serde_json::from_value(record.payload.clone()).map_err(|_| Reason::SchemaInvalid)?;
        (
            v.at_unix_ms,
            v.evidence_observed_at_unix_ms
                .ok_or(Reason::ReviewBlocked)?,
            v.valid_until_unix_ms.ok_or(Reason::ReviewBlocked)?,
        )
    };
    let mut from = at.max(observed);
    through = through.min(observed.saturating_add(freshness).min(SAFE));
    for check in &record.source_checks {
        from = from.max(check.checked_at_unix_ms);
        through = through
            .min(check.valid_until_unix_ms.ok_or(Reason::SourceBlocked)?)
            .min(check.checked_at_unix_ms.saturating_add(freshness).min(SAFE));
    }
    if from > through {
        return Err(Reason::ReviewBlocked);
    }
    Ok(Some((from, through)))
}

fn derive(
    state: &State,
    r: &Request,
    operator: &ExactRef,
    checks: &[SourceCheckData],
) -> Result<StoredRecord, Reason> {
    let mut record = fallback(r, operator).map_err(|_| Reason::SchemaInvalid)?;
    let now = r.at_unix_ms;
    let mut original = vec![];
    let mut observed = SAFE;
    let mut until = SAFE;
    match &r.control {
        Control::Consume(p) => {
            let b = CandidateBinding {
                caller: p.caller.clone(),
                assignment_revision: p.assignment_revision,
                seal_ref: p.seal_ref.clone(),
                result_artifact_ref: p.result_artifact_ref.clone(),
                source_manifest_ref: p.source_manifest_ref.clone(),
            };
            if state.slot(&p.caller)?.declaration.purpose != Purpose::Contribute
                || blocked(state, &b)
            {
                return Err(Reason::ReviewBlocked);
            }
            (observed, until) = completed(state, &b, now)?;
            original.push(snapshot(state, &p.caller, checks, now)?.clone());
        }
        Control::Verify(p) => {
            current(state, &p.candidate)?;
            current(state, &p.verifier)?;
            if p.decision != ReviewDecision::Pass {
                negative_vector(state, &p.candidate, &p.composition_vector_ref)?;
            }
            if p.candidate.caller == p.verifier.caller
                || state.slot(&p.verifier.caller)?.declaration.purpose != Purpose::Verify
            {
                return Err(Reason::ReviewBlocked);
            }
            if p.decision == ReviewDecision::Pass {
                vector(state, &p.candidate, &p.composition_vector_ref)?;
                (original, observed, until) = support(state, now)?;
                for b in [&p.candidate, &p.verifier] {
                    let (time, end) = completed(state, b, now)?;
                    observed = observed.min(time);
                    until = until.min(end);
                    original.push(snapshot(state, &b.caller, checks, now)?.clone());
                }
                let producer = state.slot(&p.candidate.caller)?;
                let verifier = state.slot(&p.verifier.caller)?;
                let selection = verifier
                    .selection
                    .as_ref()
                    .ok_or(Reason::SelectionPending)?;
                if selection.candidate.as_ref() != Some(&p.candidate)
                    || selection.composition_vector_ref.as_ref() != Some(&p.composition_vector_ref)
                    || producer
                        .selection
                        .as_ref()
                        .is_some_and(|s| s.context_ref.sha256 == selection.context_ref.sha256)
                {
                    return Err(Reason::ReviewBlocked);
                }
                let context = verifier
                    .facts
                    .admission_request
                    .as_ref()
                    .and_then(|q| q["payload"]["context_utf8"].as_str())
                    .ok_or(Reason::ReviewBlocked)?;
                let context: Value =
                    serde_json::from_str(context).map_err(|_| Reason::ReviewBlocked)?;
                verifier_context(state, &p.candidate, &context)?;
                let v = state
                    .consumed_vector
                    .as_ref()
                    .ok_or(Reason::DependencyBlocked)?;
                let mut producers: Vec<_> =
                    v.contributions.iter().map(|c| c.caller.clone()).collect();
                producers.push(p.candidate.caller.clone());
                for who in producers {
                    let s = state.slot(&who)?;
                    if s.selection
                        .as_ref()
                        .is_some_and(|p| p.context_ref.sha256 == selection.context_ref.sha256)
                    {
                        return Err(Reason::ReviewBlocked);
                    }
                    if who == p.verifier.caller || who.attempt_id == p.verifier.caller.attempt_id {
                        return Err(Reason::ReviewBlocked);
                    }
                    for k in ["native_session_id", "native_task_id"] {
                        if s.facts.observation.as_ref().map(|o| &o[k])
                            == verifier.facts.observation.as_ref().map(|o| &o[k])
                        {
                            return Err(Reason::ReviewBlocked);
                        }
                    }
                }
            }
        }
        Control::HumanDecision(p) => {
            current(state, &p.candidate)?;
            if p.decision != HumanDecision::Accept {
                negative_vector(state, &p.candidate, &p.composition_vector_ref)?;
            }
            if p.decision == HumanDecision::Accept {
                vector(state, &p.candidate, &p.composition_vector_ref)?;
                (original, observed, until) = support(state, now)?;
                let (time, end) = completed(state, &p.candidate, now)?;
                observed = observed.min(time);
                until = until.min(end);
                let (reference, pass, snapshots) =
                    latest(state, &p.candidate, "verify").ok_or(Reason::ReviewBlocked)?;
                if p.supporting_verification_ref.as_ref() != Some(reference)
                    || pass.payload["decision"] != "pass"
                    || pass.payload["composition_vector_ref"] != json!(p.composition_vector_ref)
                    || now < pass.at_unix_ms
                    || pass.valid_until_unix_ms.is_none_or(|t| now > t)
                {
                    return Err(Reason::ReviewBlocked);
                }
                let verifier: CandidateBinding =
                    serde_json::from_value(pass.payload["verifier"].clone())
                        .map_err(|_| Reason::ReviewBlocked)?;
                let (time, end) = completed(state, &verifier, now)?;
                observed = observed.min(time);
                until = until.min(end);
                // ALL original supporting-pass checks, including candidate and
                // consumed inputs, survive even when live checks have refreshed.
                if original.iter().any(|c| !snapshots.contains(c)) {
                    return Err(Reason::BindingMismatch);
                }
                original = snapshots.clone();
                observed = observed.min(
                    pass.evidence_observed_at_unix_ms
                        .ok_or(Reason::ReviewBlocked)?,
                );
                until = until.min(pass.valid_until_unix_ms.ok_or(Reason::ReviewBlocked)?);
            }
        }
        Control::Exclude(p) => {
            if !checks.is_empty()
                || state.batch.as_ref().is_none_or(|b| {
                    !b.pins.iter().any(|pin| {
                        pin.role.purpose == "contribute"
                            && pin.role.caller.assignment_id == p.assignment_id
                    })
                })
            {
                return Err(Reason::BindingMismatch);
            }
        }
        _ => return Err(Reason::Unauthorized),
    }
    if positive(&r.control) {
        original = sorted(original)?;
        if original != checks {
            return Err(Reason::SourceBlocked);
        }
        until = horizon(state, &original, now, until)?;
        let refs = check_refs(&original).map_err(|_| Reason::SourceBlocked)?;
        match &r.control {
            Control::Consume(_) => {
                let mut v: ConsumptionRecord =
                    serde_json::from_value(record.payload).map_err(|_| Reason::SchemaInvalid)?;
                v.source_check_refs = refs;
                v.evidence_observed_at_unix_ms = observed;
                v.valid_until_unix_ms = until;
                record.payload = json!(v);
            }
            _ => {
                let mut v: DecisionRecord =
                    serde_json::from_value(record.payload).map_err(|_| Reason::SchemaInvalid)?;
                v.source_check_refs = refs;
                v.evidence_observed_at_unix_ms = Some(observed);
                v.valid_until_unix_ms = Some(until);
                record.payload = json!(v);
            }
        }
        record.source_checks = original;
    } else if !checks.is_empty() {
        return Err(Reason::SourceBlocked);
    }
    Ok(record)
}
pub(super) fn reduce(state: &mut State, r: &Request, record: &StoredRecord) -> Result<(), Reason> {
    validate_record(r, record).map_err(|_| Reason::SchemaInvalid)?;
    let operator = if matches!(r.control, Control::Exclude(_)) {
        ExactRef {
            id: "unused".into(),
            sha256: "0".repeat(64),
        }
    } else {
        serde_json::from_value(record.payload["operator_ref"].clone())
            .map_err(|_| Reason::SchemaInvalid)?
    };
    if derive(state, r, &operator, &record.source_checks)? != *record {
        return Err(Reason::BindingMismatch);
    }
    let reference = reference(Domain::Record, record).map_err(|_| Reason::SchemaInvalid)?;
    if positive(&r.control) {
        for check in &record.source_checks {
            if let Some(s) = state.slots.get_mut(&check.caller)
                && s.check
                    .as_ref()
                    .is_none_or(|old| old.checked_at_unix_ms <= check.checked_at_unix_ms)
            {
                s.check = Some(check.clone());
            }
        }
    }
    match &r.control {
        Control::Consume(p) => {
            let consumption: ConsumptionRecord = serde_json::from_value(record.payload.clone())
                .map_err(|_| Reason::SchemaInvalid)?;
            state
                .consumptions
                .push((reference.clone(), consumption, record.source_checks.clone()));
            state
                .contributions
                .retain(|c| c.caller.assignment_id != p.caller.assignment_id);
            state
                .exclusions
                .retain(|e| e.assignment_id != p.caller.assignment_id);
            state.contributions.push(Contribution {
                caller: p.caller.clone(),
                assignment_revision: p.assignment_revision,
                seal_ref: p.seal_ref.clone(),
                result_artifact_ref: p.result_artifact_ref.clone(),
                source_manifest_ref: p.source_manifest_ref.clone(),
                consumption_ref: reference,
            });
            state.contributions.sort_by(|a, b| a.caller.cmp(&b.caller));
        }
        Control::Exclude(p) => {
            state
                .contributions
                .retain(|c| c.caller.assignment_id != p.assignment_id);
            state
                .exclusions
                .retain(|e| e.assignment_id != p.assignment_id);
            state.exclusions.push(Exclusion {
                assignment_id: p.assignment_id.clone(),
                decision_ref: reference,
                reason: p.reason.clone(),
            });
            state
                .exclusions
                .sort_by(|a, b| a.assignment_id.cmp(&b.assignment_id));
        }
        _ => state.decisions.push((
            reference,
            serde_json::from_value(record.payload.clone()).map_err(|_| Reason::SchemaInvalid)?,
            record.source_checks.clone(),
        )),
    }
    Ok(())
}

pub(super) struct SourcePin {
    who: Caller,
    resolver: *const crate::native_sources::SourceResolver,
    resolved: *const crate::native_sources::ResolvedSources,
    check: *const crate::native_sources::SourceCheck,
}
fn live_source<'a>(
    state: &State,
    caller: &'a TrustedCoordinationCaller,
    who: &Caller,
    now: u64,
) -> Result<SelectedSources<'a>, Reason> {
    let slot = state.slot(who)?;
    slot.selection.as_ref().ok_or(Reason::SelectionPending)?;
    let live = caller
        .host
        .sources(who, slot.revision, now)
        .map_err(|_| Reason::SourceBlocked)?;
    validate_live_source(state, caller, who, now, &live)?;
    Ok(live)
}
fn validate_live_source(
    state: &State,
    caller: &TrustedCoordinationCaller,
    who: &Caller,
    now: u64,
    live: &SelectedSources<'_>,
) -> Result<(), Reason> {
    validate_live_source_access(
        state,
        super::authority_callbacks::NativeAccess::ordinary(caller),
        who,
        now,
        live,
    )
}
fn validate_live_source_access(
    state: &State,
    access: super::authority_callbacks::NativeAccess<'_>,
    who: &Caller,
    now: u64,
    live: &SelectedSources<'_>,
) -> Result<(), Reason> {
    let caller = access.caller;
    let slot = state.slot(who)?;
    let s = slot.selection.as_ref().ok_or(Reason::SelectionPending)?;
    if access.importing() {
        access
            .validate_sources(live, now)
            .map_err(|_| Reason::SourceBlocked)?;
    } else {
        caller
            .domain
            .callback(|| {
                live.resolver.validate(live.resolved, live.check, now)?;
                #[cfg(all(test, target_os = "linux"))]
                if let Some(hooks) = &caller.candidate_hooks {
                    hooks.source_validated(
                        super::positive_publisher::CandidatePublicProbe::new(caller),
                    )?;
                }
                Ok(())
            })
            .map_err(|_| Reason::SourceBlocked)?;
    }
    let m = live.resolved.manifest();
    let p = live.resolved.packet();
    let pin = state
        .batch
        .as_ref()
        .and_then(|b| b.pins.iter().find(|p| p.role.caller == *who))
        .ok_or(Reason::Unauthorized)?;
    if *live.resolved.manifest_ref() != s.source_manifest_ref
        || m["caller"] != json!(who)
        || m["assignment_revision"] != slot.revision
        || m["policy_sha256"] != slot.declaration.scope_ref.sha256
        || m["context_sha256"] != s.context_ref.sha256
        || m["inputs_sha256"] != s.inputs_ref.sha256
        || m["packet_ref"] != json!(s.packet_ref)
        || p["request"]["caller"] != json!(who)
        || p["request"]["assignment_revision"] != slot.revision
        || m["selection_basis_ref"] != json!(pin.role.source_constraints_ref)
        || p["request"]["purpose"] != pin.role.purpose
    {
        return Err(Reason::BindingMismatch);
    }
    Ok(())
}

struct ReportingSource<'a> {
    live: SelectedSources<'a>,
    row_valid: Option<bool>,
    semantic_valid: Option<Result<(), Reason>>,
}
/// One evaluation captures the actual callback tuple and its validation result.
/// No second lookup can substitute a different check or a longer live horizon.
pub(super) struct ReportingSources<'a, 'w> {
    state: &'a State,
    caller: &'a TrustedCoordinationCaller,
    access: super::authority_callbacks::NativeAccess<'a>,
    now: u64,
    age: u64,
    window: Option<&'w mut MaterialWindow>,
    captured: std::collections::BTreeMap<(Caller, u64), ReportingSource<'a>>,
    failed: std::collections::BTreeMap<(Caller, u64), crate::Error>,
}
impl<'a, 'w> ReportingSources<'a, 'w> {
    pub fn new(
        state: &'a State,
        caller: &'a TrustedCoordinationCaller,
        now: u64,
        age: u64,
        window: Option<&'w mut MaterialWindow>,
    ) -> Self {
        Self::with_access(
            state,
            super::authority_callbacks::NativeAccess::ordinary(caller),
            now,
            age,
            window,
        )
    }
    pub(super) fn with_access(
        state: &'a State,
        access: super::authority_callbacks::NativeAccess<'a>,
        now: u64,
        age: u64,
        window: Option<&'w mut MaterialWindow>,
    ) -> Self {
        Self {
            state,
            caller: access.caller,
            access,
            now,
            age: age.min(state.freshness),
            window,
            captured: Default::default(),
            failed: Default::default(),
        }
    }
    pub fn select(&mut self, who: &Caller, revision: u64) -> crate::Result<SelectedSources<'a>> {
        let key = (who.clone(), revision);
        if let Some(error) = self.failed.get(&key) {
            return Err(error.clone());
        }
        if !self.captured.contains_key(&key) {
            let live = match self.access.sources(who, revision, self.now) {
                Ok(live) => live,
                Err(error) => {
                    if let Some(w) = &mut self.window {
                        w.bounded = false;
                    }
                    self.failed.insert(key, error.clone());
                    return Err(error);
                }
            };
            if let Some(w) = &mut self.window {
                match serde_json::from_value::<SourceCheckData>(live.check.data().clone()) {
                    Ok(data) if data.validate().is_ok() => w.source(&data, self.age),
                    _ => w.bounded = false,
                }
            }
            self.captured.insert(
                key.clone(),
                ReportingSource {
                    live,
                    row_valid: None,
                    semantic_valid: None,
                },
            );
        }
        let live = &self.captured[&key].live;
        Ok(SelectedSources {
            resolver: live.resolver,
            resolved: live.resolved,
            check: live.check,
        })
    }
    pub fn row_validated(&mut self, who: &Caller, revision: u64, valid: bool) {
        if let Some(captured) = self.captured.get_mut(&(who.clone(), revision)) {
            captured.row_valid = Some(valid);
        }
        if !valid && let Some(w) = &mut self.window {
            w.bounded = false;
        }
    }
    fn live(&mut self, who: &Caller) -> Result<SelectedSources<'a>, Reason> {
        let revision = self.state.slot(who)?.revision;
        let live = self
            .select(who, revision)
            .map_err(|_| Reason::SourceBlocked)?;
        let captured = self.captured.get_mut(&(who.clone(), revision)).unwrap();
        let outcome = *captured.semantic_valid.get_or_insert_with(|| {
            validate_live_source_access(self.state, self.access, who, self.now, &live)
        });
        if outcome.is_err()
            && let Some(w) = &mut self.window
        {
            w.bounded = false;
        }
        outcome?;
        Ok(live)
    }
}
pub(super) fn live_record(
    state: &State,
    r: &Request,
    operator: &ExactRef,
    caller: &TrustedCoordinationCaller,
) -> Result<(StoredRecord, Vec<SourcePin>), Reason> {
    let mut originals = vec![];
    let mut fresh = vec![];
    match &r.control {
        Control::Consume(p) => fresh.push(p.caller.clone()),
        Control::Verify(p) if p.decision == ReviewDecision::Pass => {
            originals = support(state, r.at_unix_ms)?.0;
            fresh.extend([p.candidate.caller.clone(), p.verifier.caller.clone()]);
        }
        Control::HumanDecision(p) if p.decision == HumanDecision::Accept => {
            support(state, r.at_unix_ms)?;
            let (_, _, checks) =
                latest(state, &p.candidate, "verify").ok_or(Reason::ReviewBlocked)?;
            originals = checks.clone();
        }
        _ => {}
    }
    let mut pins = vec![];
    let mut collected = vec![];
    for who in fresh.iter().chain(originals.iter().map(|c| &c.caller)) {
        let live = live_source(state, caller, who, r.at_unix_ms)?;
        let data: SourceCheckData =
            serde_json::from_value(live.check.data().clone()).map_err(|_| Reason::SourceBlocked)?;
        data.validate().map_err(|_| Reason::SourceBlocked)?;
        if let Some(old) = originals.iter().find(|c| c.caller == *who) {
            if old.source_manifest_ref != data.source_manifest_ref
                || old.assignment_revision != data.assignment_revision
                || old.applicability_generation != data.applicability_generation
                || old.applicability_refs != data.applicability_refs
                || old.decision_refs != data.decision_refs
            {
                return Err(Reason::SourceBlocked);
            }
        } else {
            collected.push(data);
        }
        pins.push(SourcePin {
            who: who.clone(),
            resolver: std::ptr::from_ref(live.resolver),
            resolved: std::ptr::from_ref(live.resolved),
            check: std::ptr::from_ref(live.check),
        });
    }
    let mut checks = originals;
    checks.extend(collected);
    let record = derive(state, r, operator, &sorted(checks)?)?;
    Ok((record, pins))
}
pub(super) fn pin_sources(
    state: &State,
    r: &Request,
    caller: &TrustedCoordinationCaller,
    pins: &[SourcePin],
) -> Result<(), Reason> {
    for pin in pins {
        let live = live_source(state, caller, &pin.who, r.at_unix_ms)?;
        if !std::ptr::eq(pin.resolver, live.resolver)
            || !std::ptr::eq(pin.resolved, live.resolved)
            || !std::ptr::eq(pin.check, live.check)
        {
            return Err(Reason::SourceBlocked);
        }
    }
    Ok(())
}

pub(super) fn dependencies(
    state: &State,
    r: &Request,
    caller: &TrustedCoordinationCaller,
) -> Result<(), Reason> {
    dependencies_captured(state, r, caller).map(|_| ())
}

pub(super) fn dependencies_captured<'a>(
    state: &State,
    r: &Request,
    caller: &'a TrustedCoordinationCaller,
) -> Result<super::controller::EffectDependencies<'a>, Reason> {
    let mut captured = super::controller::EffectDependencies::new(r.at_unix_ms);
    let who = match &r.control {
        Control::FinalizeSlot(p) => &p.caller,
        Control::PrepareEffect(p) if p.operation == PilotOperation::Admit => &p.caller,
        _ => return Ok(captured),
    };
    let s = state.slot(who)?;
    if s.declaration.purpose == Purpose::Contribute {
        return Ok(captured);
    }
    for c in &state.contributions {
        let b = contribution_binding(c);
        captured.through(completed(state, &b, r.at_unix_ms)?.1)?;
        if blocked(state, &b) {
            return Err(Reason::ReviewBlocked);
        }
        let (_, record, checks) = state
            .consumptions
            .iter()
            .find(|(reference, _, _)| *reference == c.consumption_ref)
            .ok_or(Reason::DependencyBlocked)?;
        if r.at_unix_ms < record.at_unix_ms || r.at_unix_ms > record.valid_until_unix_ms {
            return Err(Reason::ReviewBlocked);
        }
        captured.through(record.valid_until_unix_ms)?;
        for old in checks {
            snapshot(state, &old.caller, checks, r.at_unix_ms)?;
            captured.through(old.valid_until_unix_ms.ok_or(Reason::SourceBlocked)?)?;
            let live = live_source(state, caller, &old.caller, r.at_unix_ms)?;
            if live.check.data()["applicability_generation"] != json!(old.applicability_generation)
            {
                return Err(Reason::SourceBlocked);
            }
            captured.source(live)?;
        }
    }
    if s.declaration.purpose == Purpose::Verify {
        let candidate = state.candidate.as_ref().ok_or(Reason::DependencyBlocked)?;
        captured.through(completed(state, candidate, r.at_unix_ms)?.1)?;
        captured.source(live_source(state, caller, &candidate.caller, r.at_unix_ms)?)?;
    }
    Ok(captured)
}
/// Size-only DATA, never a proof or review grant. Check the required completion
/// record with actual known snapshots before native admission. Unknown future
/// seal/artifact/operator identifiers use their maximal supported sizes.
pub(super) fn preflight_control(
    state: &State,
    r: &Request,
    own: &SourceCheckData,
    caller: &TrustedCoordinationCaller,
) -> Result<(), Reason> {
    if !matches!(
        &r.control,
        Control::FinalizeSlot(_)
            | Control::PrepareEffect(PrepareEffect {
                operation: PilotOperation::Admit,
                ..
            })
    ) {
        return Ok(());
    }
    let frame = completion_frame(state, r, own, caller, "\u{1}")?;
    if encode(&frame).map_err(|_| Reason::StorageLimit)?.len() > LIMIT {
        return Err(Reason::StorageLimit);
    }
    Ok(())
}
pub(super) fn completion_frame(
    state: &State,
    r: &Request,
    own: &SourceCheckData,
    caller: &TrustedCoordinationCaller,
    padding: &str,
) -> Result<Frame, Reason> {
    let slot = state.slot(&own.caller)?;
    let pad = ExactRef {
        id: padding.repeat(128),
        sha256: "0".repeat(64),
    };
    let future = |who: Caller, revision: u64, source: ExactRef| CandidateBinding {
        caller: who,
        assignment_revision: revision,
        seal_ref: pad.clone(),
        result_artifact_ref: pad.clone(),
        source_manifest_ref: source,
    };
    let mut checks = vec![];
    let control = if slot.declaration.purpose == Purpose::Contribute {
        checks.push(own.clone());
        Control::Consume(Consume {
            caller: own.caller.clone(),
            assignment_revision: own.assignment_revision,
            seal_ref: pad.clone(),
            result_artifact_ref: pad.clone(),
            source_manifest_ref: own.source_manifest_ref.clone(),
        })
    } else {
        for c in &state.contributions {
            let (_, _, original) = state
                .consumptions
                .iter()
                .find(|(reference, _, _)| *reference == c.consumption_ref)
                .ok_or(Reason::DependencyBlocked)?;
            checks.extend(original.clone());
        }
        let (candidate, verifier, vector) = if slot.declaration.purpose == Purpose::Compose {
            let verifier = state
                .batch
                .as_ref()
                .and_then(|b| b.pins.iter().find(|p| p.role.purpose == "verify"))
                .ok_or(Reason::DependencyBlocked)?
                .role
                .caller
                .clone();
            let selection = match &r.control {
                Control::FinalizeSlot(p) => &p.selection,
                _ => slot.selection.as_ref().ok_or(Reason::SelectionPending)?,
            };
            (
                future(
                    own.caller.clone(),
                    own.assignment_revision,
                    own.source_manifest_ref.clone(),
                ),
                future(verifier, SAFE, pad.clone()),
                selection
                    .composition_vector_ref
                    .clone()
                    .ok_or(Reason::DependencyBlocked)?,
            )
        } else {
            let candidate = state.candidate.clone().ok_or(Reason::DependencyBlocked)?;
            let selected = live_source(state, caller, &candidate.caller, r.at_unix_ms)?;
            checks.push(
                serde_json::from_value(selected.check.data().clone())
                    .map_err(|_| Reason::SourceBlocked)?,
            );
            let vector = state
                .slot(&candidate.caller)?
                .selection
                .as_ref()
                .and_then(|s| s.composition_vector_ref.clone())
                .ok_or(Reason::DependencyBlocked)?;
            (
                candidate,
                future(
                    own.caller.clone(),
                    own.assignment_revision,
                    own.source_manifest_ref.clone(),
                ),
                vector,
            )
        };
        checks.push(own.clone());
        Control::Verify(Box::new(Verify {
            candidate,
            verifier,
            composition_vector_ref: vector,
            decision: ReviewDecision::Pass,
            evidence_refs: vec![],
        }))
    };
    let request = Request {
        contract: CONTRACT.into(),
        authority_id: r.authority_id.clone(),
        request_id: "\u{1}".repeat(128),
        expected_revision: SAFE,
        at_unix_ms: SAFE,
        control,
    };
    let mut record = fallback(&request, &pad).map_err(|_| Reason::StorageLimit)?;
    record.source_checks = sorted(checks)?;
    record.payload["source_check_refs"] =
        json!(check_refs(&record.source_checks).map_err(|_| Reason::StorageLimit)?);
    record.payload["evidence_observed_at_unix_ms"] = json!(SAFE);
    record.payload["valid_until_unix_ms"] = json!(SAFE);
    let reference = ExactRef {
        id: "0".repeat(64),
        sha256: "0".repeat(64),
    };
    let frame = Frame {
        contract: CONTRACT.into(),
        authority_id: r.authority_id.clone(),
        revision: SAFE,
        previous_ref: Some(reference.clone()),
        phase: Phase::Stage,
        request_ref: reference.clone(),
        request: Some(request),
        record: Some(record),
        receipt: Some(Receipt {
            contract: CONTRACT.into(),
            authority_id: r.authority_id.clone(),
            request_id: "\u{1}".repeat(128),
            request_sha256: "0".repeat(64),
            revision: SAFE,
            outcome: Outcome::Recorded,
            reason: None,
            record_ref: Some(reference),
        }),
        stage_ref: None,
        at_unix_ms: SAFE,
    };
    Ok(frame)
}
pub(super) fn accepted(state: &State, candidate: &CandidateBinding, now: u64) -> bool {
    // Record refs address content, not operation identity. A later identical
    // pass can have the same Ref and still supersedes the earlier acceptance.
    let human_index = state.decisions.iter().rposition(|(_, r, _)| {
        r.operation == "human_decision" && r.payload["candidate"] == json!(candidate)
    });
    let pass_index = state.decisions.iter().rposition(|(_, r, _)| {
        r.operation == "verify" && r.payload["candidate"] == json!(candidate)
    });
    if !matches!((human_index,pass_index),(Some(h),Some(p)) if h>p) {
        return false;
    }
    let Some((_, human, _)) = latest(state, candidate, "human_decision") else {
        return false;
    };
    let Some((pass, review, _)) = latest(state, candidate, "verify") else {
        return false;
    };
    human.payload["decision"] == "accept"
        && review.payload["decision"] == "pass"
        && human.supporting_verification_ref.as_ref() == Some(pass)
        && human.at_unix_ms <= now
        && human.valid_until_unix_ms.is_some_and(|t| now <= t)
        && support(state, now).is_ok()
        && completed(state, candidate, now).is_ok()
}
pub(super) fn acceptance_current(
    state: &State,
    candidate: &CandidateBinding,
    now: u64,
    caller: &TrustedCoordinationCaller,
) -> bool {
    acceptance_at_age(state, candidate, now, state.freshness, caller)
}
pub(super) fn acceptance_at_age(
    state: &State,
    candidate: &CandidateBinding,
    now: u64,
    max_age: u64,
    caller: &TrustedCoordinationCaller,
) -> bool {
    acceptance_with(state, candidate, now, max_age, |old| {
        live_source(state, caller, &old.caller, now)
            .is_ok_and(|live| matching_live_check(old, &live))
    })
}
pub(super) fn reporting_acceptance_at_age(
    state: &State,
    candidate: &CandidateBinding,
    now: u64,
    max_age: u64,
    sources: &mut ReportingSources<'_, '_>,
) -> bool {
    acceptance_with(state, candidate, now, max_age, |old| {
        sources
            .live(&old.caller)
            .is_ok_and(|live| matching_live_check(old, &live))
    })
}
fn matching_live_check(old: &SourceCheckData, live: &SelectedSources<'_>) -> bool {
    live.check.data()["applicability_generation"] == json!(old.applicability_generation)
        && live.check.data()["applicability_refs"] == json!(old.applicability_refs)
        && live.check.data()["decision_refs"] == json!(old.decision_refs)
}
fn acceptance_with(
    state: &State,
    candidate: &CandidateBinding,
    now: u64,
    max_age: u64,
    mut live_matches: impl FnMut(&SourceCheckData) -> bool,
) -> bool {
    if !accepted(state, candidate, now) {
        return false;
    }
    let Some((_, record, checks)) = latest(state, candidate, "human_decision") else {
        return false;
    };
    let freshness = state.freshness.min(max_age);
    if !record
        .evidence_observed_at_unix_ms
        .is_some_and(|at| at <= now && now - at <= freshness)
        || checks.iter().any(|c| !c.current(now, freshness))
    {
        return false;
    }
    checks.iter().all(&mut live_matches)
}

/// Reporting uses retained decisions, not renewed decisions derived from a query.
/// This shares the semantic validator and local source selection with mutation
/// preflight, but never performs native reads or publishes anything.
pub(super) fn reporting_decisions(
    state: &State,
    who: &Caller,
    now: u64,
    max_age: u64,
    sources: &mut ReportingSources<'_, '_>,
) -> (Vec<ExactRef>, Vec<ExactRef>, Vec<String>) {
    let mut verification = vec![];
    let mut human = vec![];
    let mut blockers = std::collections::BTreeSet::new();
    for (index, (reference, record, checks)) in state.decisions.iter().enumerate() {
        if record.payload["candidate"]["caller"] != json!(who)
            && !(record.operation == "verify" && record.payload["verifier"]["caller"] == json!(who))
        {
            continue;
        }
        let mut applicable = || -> Result<(), &'static str> {
            let candidate: CandidateBinding =
                serde_json::from_value(record.payload["candidate"].clone())
                    .map_err(|_| "decision_binding_inapplicable")?;
            if state.decisions[index + 1..].iter().any(|(_, later, _)| {
                later.operation == record.operation
                    && later.payload["candidate"] == record.payload["candidate"]
            }) {
                return Err("decision_superseded");
            }
            let control: Control = serde_json::from_value(json!({
                "operation": record.operation, "payload": record.payload
            }))
            .map_err(|_| "decision_binding_inapplicable")?;
            if now < record.at_unix_ms {
                return Err("decision_future");
            }
            if positive(&control) {
                let freshness = state.freshness.min(max_age);
                if record.valid_until_unix_ms.is_none_or(|t| now > t)
                    || !record
                        .evidence_observed_at_unix_ms
                        .is_some_and(|t| t <= now && now - t <= freshness)
                    || checks.iter().any(|c| !c.current(now, freshness))
                {
                    return Err("decision_expired");
                }
                if record.operation == "human_decision" && !accepted(state, &candidate, now) {
                    return Err("decision_support_inapplicable");
                }
                for old in checks {
                    let live = sources
                        .live(&old.caller)
                        .map_err(|_| "decision_source_inapplicable")?;
                    let data = live.check.data();
                    if data["assignment_revision"] != old.assignment_revision
                        || data["source_manifest_ref"] != json!(old.source_manifest_ref)
                        || data["applicability_generation"] != json!(old.applicability_generation)
                        || data["applicability_refs"] != json!(old.applicability_refs)
                        || data["decision_refs"] != json!(old.decision_refs)
                    {
                        return Err("decision_source_inapplicable");
                    }
                }
            }
            let request = Request {
                contract: CONTRACT.into(),
                authority_id: sources.caller.authority.clone(),
                request_id: "report-applicability".into(),
                expected_revision: 0,
                at_unix_ms: now,
                control,
            };
            derive(state, &request, &record.operator_ref, checks)
                .map_err(|_| "decision_binding_inapplicable")?;
            Ok(())
        };
        match applicable() {
            Ok(()) if record.operation == "verify" => verification.push(reference.clone()),
            Ok(()) => human.push(reference.clone()),
            Err(code) => {
                blockers.insert(code.to_owned());
            }
        }
    }
    verification.sort();
    verification.dedup();
    human.sort();
    human.dedup();
    (verification, human, blockers.into_iter().collect())
}
