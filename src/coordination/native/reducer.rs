use super::{trust::*, types::*, *};
use crate::native_delivery::{
    self as c, WireData,
    wire::{Caller, CompositionVector, Contribution, Exclusion},
};
use serde_json::{Value, json};
use std::collections::BTreeMap;

#[derive(Clone, Default)]
pub(super) struct State {
    pub batch: Option<SelectedBatchAuthority>,
    pub freshness: u64,
    pub slots: BTreeMap<Caller, Slot>,
    // Only confirmed typed services populate consumption/decision history.
    // Native result import establishes availability, never review or acceptance.
    pub contributions: Vec<Contribution>,
    pub exclusions: Vec<Exclusion>,
    pub candidate: Option<CandidateBinding>,
    pub consumed_vector: Option<CompositionVector>,
    pub pending_vectors: BTreeMap<Caller, CompositionVector>,
    pub consumptions: Vec<(ExactRef, ConsumptionRecord, Vec<SourceCheckData>)>,
    pub decisions: Vec<(ExactRef, DecisionRecord, Vec<SourceCheckData>)>,
}
#[derive(Clone)]
pub(super) struct Slot {
    pub declaration: DeclareSlot,
    pub revision: u64,
    pub selection: Option<Selection>,
    pub check: Option<SourceCheckData>,
    pub effects: Vec<PrepareEffect>,
    pub claims: Vec<(ExactRef, RecordClaim)>,
    pub unknown: Option<UnknownReason>,
    pub unknown_at: Option<u64>,
    pub facts: Facts,
}
#[derive(Clone)]
pub(super) struct Facts {
    pub receipts: Vec<Value>,
    pub store_binding_ref: Option<ExactRef>,
    pub admission_request: Option<Value>,
    pub reservation: Option<Value>,
    pub admission: Option<Value>,
    pub cancellation: Option<Value>,
    pub seal: Option<Value>,
    pub observation: Option<Value>,
    pub origin: Origin,
}
impl Default for Facts {
    fn default() -> Self {
        Self {
            receipts: vec![],
            store_binding_ref: None,
            admission_request: None,
            reservation: None,
            admission: None,
            cancellation: None,
            seal: None,
            observation: None,
            origin: Origin::Unestablished,
        }
    }
}
impl Slot {
    pub fn open(&self) -> bool {
        self.unknown.is_none()
            && self.facts.admission.is_none()
            && self.facts.cancellation.is_none()
            && self.facts.seal.is_none()
            && self.facts.observation.as_ref().is_none_or(|o| {
                o["state"] == "reserved"
                    && o["execution_id"].is_null()
                    && o["local_termination"] == "not_observed"
            })
    }
    pub fn usable_reservation(&self) -> bool {
        self.open()
            && self
                .facts
                .observation
                .as_ref()
                .is_none_or(|o| self.observation_covers_receipts(o))
            && self
                .facts
                .reservation
                .as_ref()
                .is_some_and(|r| r["outcome"] == "reserved")
            && self.facts.origin != Origin::Unestablished
    }
    pub fn terminal(&self) -> bool {
        self.unknown.is_none()
            && self.facts.observation.as_ref().is_some_and(|o| {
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
    pub fn observation_covers_receipts(&self, o: &Value) -> bool {
        self.facts
            .receipts
            .iter()
            .all(|r| o["authority_revision"].as_u64() >= r["authority_revision"].as_u64())
    }
    pub fn proven_no_execution(&self) -> bool {
        self.unknown.is_none()
            && self.facts.admission.is_none()
            && self.facts.cancellation.is_none()
            && self.facts.observation.is_none()
            && self.facts.seal.is_none()
            && self.facts.reservation.as_ref().is_some_and(|r| {
                r["outcome"] == "rejected"
                    && r["facts"]["execution_authorized"] == false
                    && r["facts"]["execution_id"].is_null()
                    && r["facts"]["reservation_ref"].is_null()
            })
    }
}
fn check_selection<'a>(
    checks: &'a [SourceCheckData],
    caller: &Caller,
    revision: u64,
    selection: &Selection,
    now: u64,
    freshness: u64,
) -> Result<&'a SourceCheckData, Reason> {
    let [check] = checks else {
        return Err(Reason::SourceBlocked);
    };
    if check.validate().is_err()
        || check.caller != *caller
        || check.assignment_revision != revision
        || check.source_manifest_ref != selection.source_manifest_ref
        || !check.current(now, freshness)
        || check
            .valid_until_unix_ms
            .is_some_and(|t| t > check.checked_at_unix_ms.saturating_add(freshness).min(SAFE))
    {
        return Err(Reason::SourceBlocked);
    }
    Ok(check)
}
impl State {
    /// Current eligibility only. Preparation uniqueness and insertion stay in
    /// reduce; the controller uses this same validator without replaying apply.
    pub(super) fn effect_eligibility(
        &self,
        p: &PrepareEffect,
        checks: &[SourceCheckData],
        now: u64,
    ) -> Result<(), Reason> {
        let s = self.slot(&p.caller)?;
        if s.revision != p.assignment_revision {
            return Err(Reason::RevisionConflict);
        }
        if s.unknown.is_some() && p.operation != PilotOperation::Cancel {
            return Err(Reason::NativeUnknown);
        }
        match p.operation {
            PilotOperation::Reserve => {
                if !s.open() || s.facts.reservation.is_some() {
                    return Err(Reason::SelectionClosed);
                }
                if s.declaration.purpose == Purpose::Contribute && !self.composer_reserved() {
                    return Err(Reason::DependencyBlocked);
                }
                if let Some(selection) = &s.selection {
                    check_selection(
                        checks,
                        &p.caller,
                        s.revision,
                        selection,
                        now,
                        self.freshness,
                    )?;
                } else if !checks.is_empty() {
                    return Err(Reason::SchemaInvalid);
                }
            }
            PilotOperation::Admit => {
                let selection = s.selection.as_ref().ok_or(Reason::SelectionPending)?;
                if !s.usable_reservation() {
                    return Err(Reason::NativeUnknown);
                }
                self.dependencies(s.declaration.purpose, &p.caller, s.revision, selection)?;
                check_selection(
                    checks,
                    &p.caller,
                    s.revision,
                    selection,
                    now,
                    self.freshness,
                )?;
            }
            PilotOperation::Cancel => {
                if s.facts.reservation.is_none() || s.terminal() {
                    return Err(Reason::NativeUnknown);
                }
                if !checks.is_empty() {
                    return Err(Reason::SchemaInvalid);
                }
            }
        }
        Ok(())
    }
    pub fn slot(&self, caller: &Caller) -> Result<&Slot, Reason> {
        self.slots.get(caller).ok_or(Reason::BindingMismatch)
    }
    pub fn target(&self, p: &FinalizeSlot) -> Result<u64, Reason> {
        // Overflow is rejected before any host packet preparation.
        let target = p
            .expected_assignment_revision
            .checked_add(1)
            .filter(|n| *n <= SAFE)
            .ok_or(Reason::SchemaInvalid)?;
        let s = self.slot(&p.caller)?;
        if s.revision != p.expected_assignment_revision {
            return Err(Reason::RevisionConflict);
        }
        if s.selection.is_some() || s.declaration.purpose == Purpose::Contribute || !s.open() {
            return Err(Reason::SelectionClosed);
        }
        Ok(target)
    }
    pub fn composer_reserved(&self) -> bool {
        self.batch.as_ref().is_some_and(|b| {
            b.pins
                .iter()
                .find(|p| p.role.purpose == "compose")
                .and_then(|p| self.slots.get(&p.role.caller))
                .is_some_and(Slot::usable_reservation)
        })
    }
    pub fn composition(&self, caller: &Caller, revision: u64) -> Result<CompositionVector, Reason> {
        let b = self.batch.as_ref().ok_or(Reason::AuthorityUnknown)?;
        let contributors: Vec<_> = b
            .pins
            .iter()
            .filter(|p| p.role.purpose == "contribute")
            .collect();
        if contributors.iter().any(|p| {
            !self.contributions.iter().any(|c| c.caller == p.role.caller)
                && !self
                    .exclusions
                    .iter()
                    .any(|e| e.assignment_id == p.role.caller.assignment_id)
        }) {
            return Err(Reason::DependencyBlocked);
        }
        // Revalidate current consumption pins, never accept a worker-supplied vector.
        for c in &self.contributions {
            let s = self.slot(&c.caller)?;
            if s.revision != c.assignment_revision
                || s.selection
                    .as_ref()
                    .is_none_or(|x| x.source_manifest_ref != c.source_manifest_ref)
                || s.unknown.is_some()
                || !s.terminal()
            {
                return Err(Reason::DependencyBlocked);
            }
        }
        let v = CompositionVector {
            contract: c::REPORTING.into(),
            run_id: caller.run_id.clone(),
            composer_caller: caller.clone(),
            composer_revision: revision,
            contributions: self.contributions.clone(),
            exclusions: self.exclusions.clone(),
        };
        v.validate().map_err(|_| Reason::DependencyBlocked)?;
        Ok(v)
    }
    pub fn dependencies(
        &self,
        purpose: Purpose,
        caller: &Caller,
        target: u64,
        selection: &Selection,
    ) -> Result<(), Reason> {
        match purpose {
            Purpose::Contribute => {
                if selection.composition_vector_ref.is_some() || selection.candidate.is_some() {
                    return Err(Reason::BindingMismatch);
                }
            }
            Purpose::Compose => {
                let v = self.composition(caller, target)?;
                let sha = c_hash(c::ReportingDomain::CompositionVector, &v)
                    .map_err(|_| Reason::BindingMismatch)?;
                if selection.candidate.is_some()
                    || selection
                        .composition_vector_ref
                        .as_ref()
                        .is_none_or(|r| r.sha256 != sha)
                {
                    return Err(Reason::DependencyBlocked);
                }
            }
            Purpose::Verify => {
                let candidate = self.candidate.as_ref().ok_or(Reason::DependencyBlocked)?;
                let v = self
                    .consumed_vector
                    .as_ref()
                    .ok_or(Reason::DependencyBlocked)?;
                // Frozen vector keeps COMPOSER revision, never verifier target.
                let composer = self.slot(&candidate.caller)?;
                if candidate.caller == *caller
                    || candidate.assignment_revision != composer.revision
                    || !composer.terminal()
                    || composer.unknown.is_some()
                    || v.composer_caller != candidate.caller
                    || v.composer_revision != candidate.assignment_revision
                    || selection.candidate.as_ref() != Some(candidate)
                    || self.composition(&v.composer_caller, v.composer_revision)? != *v
                {
                    return Err(Reason::DependencyBlocked);
                }
                let sha = c_hash(c::ReportingDomain::CompositionVector, v)
                    .map_err(|_| Reason::BindingMismatch)?;
                if selection
                    .composition_vector_ref
                    .as_ref()
                    .is_none_or(|r| r.sha256 != sha)
                {
                    return Err(Reason::DependencyBlocked);
                }
            }
        }
        Ok(())
    }
    #[cfg(test)]
    pub fn reduce(
        &mut self,
        request: &Request,
        checks: &[SourceCheckData],
        caller: &TrustedCoordinationCaller,
    ) -> Result<(), Reason> {
        self.reduce_selected(request, checks, &caller.batches)
    }
    pub(super) fn reduce_selected(
        &mut self,
        request: &Request,
        checks: &[SourceCheckData],
        batches: &[SelectedBatchAuthority],
    ) -> Result<(), Reason> {
        let control = request.control().map_err(|_| Reason::SchemaInvalid)?;
        match control {
            Control::ImportNative(_)
            | Control::Consume(_)
            | Control::Exclude(_)
            | Control::Verify(_)
            | Control::HumanDecision(_) => return Err(Reason::Unauthorized),
            Control::BindBatch(p) => {
                if !checks.is_empty() {
                    return Err(Reason::SchemaInvalid);
                }
                let b = batches
                    .iter()
                    .find(|b| b.batch_ref == p.batch_ref)
                    .ok_or(Reason::Unauthorized)?;
                if p.authorized_batch_vector_ref != b.batch.authorized_batch_vector_ref
                    || p.previous_batch_ref != self.batch.as_ref().map(|b| b.batch_ref.clone())
                {
                    return Err(Reason::BindingMismatch);
                }
                if self
                    .batch
                    .as_ref()
                    .is_some_and(|old| old.batch_ref == b.batch_ref)
                {
                    return Err(Reason::BindingMismatch);
                }
                for pin in &b.pins {
                    if let Some(s) = self.slots.get(&pin.role.caller) {
                        if !matches_pin(&s.declaration, pin) {
                            return Err(Reason::BindingMismatch);
                        }
                    }
                }
                self.batch = Some(b.clone());
                self.freshness = p.freshness_ms;
            }
            Control::DeclareSlot(p) => {
                let p = *p;
                let b = self.batch.as_ref().ok_or(Reason::AuthorityUnknown)?;
                let pin = b
                    .pins
                    .iter()
                    .find(|pin| pin.role.caller == p.caller)
                    .ok_or(Reason::Unauthorized)?;
                if !matches_pin(&p, pin) || self.slots.contains_key(&p.caller) {
                    return Err(Reason::BindingMismatch);
                }
                let previous = self
                    .slots
                    .values()
                    .filter(|s| {
                        s.declaration.caller.assignment_id == p.caller.assignment_id
                            && s.declaration.caller.run_id == p.caller.run_id
                    })
                    .max_by_key(|s| s.revision);
                let revision = if let Some(previous) = previous {
                    if p.previous_attempt_id.as_ref()
                        != Some(&previous.declaration.caller.attempt_id)
                        || !(previous.terminal() || previous.proven_no_execution())
                        || previous.facts.observation.as_ref().is_some_and(|o| {
                            o["observed_at_unix_ms"]
                                .as_u64()
                                .is_some_and(|at| at > request.at_unix_ms)
                        })
                    {
                        return Err(Reason::NativeUnknown);
                    }
                    previous
                        .revision
                        .checked_add(1)
                        .filter(|r| *r <= SAFE)
                        .ok_or(Reason::SchemaInvalid)?
                } else {
                    if p.previous_attempt_id.is_some() {
                        return Err(Reason::BindingMismatch);
                    }
                    1
                };
                let check = if let Some(selection) = &p.selection {
                    self.dependencies(p.purpose, &p.caller, revision, selection)?;
                    Some(
                        check_selection(
                            checks,
                            &p.caller,
                            revision,
                            selection,
                            request.at_unix_ms,
                            self.freshness,
                        )?
                        .clone(),
                    )
                } else {
                    if p.purpose == Purpose::Contribute || !checks.is_empty() {
                        return Err(Reason::SelectionPending);
                    }
                    None
                };
                let frozen = if p.purpose == Purpose::Compose && p.selection.is_some() {
                    Some(self.composition(&p.caller, revision)?)
                } else {
                    None
                };
                let who = p.caller.clone();
                self.slots.insert(
                    p.caller.clone(),
                    Slot {
                        selection: p.selection.clone(),
                        declaration: p,
                        revision,
                        check,
                        effects: vec![],
                        claims: vec![],
                        unknown: None,
                        unknown_at: None,
                        facts: Facts::default(),
                    },
                );
                if let Some(vector) = frozen {
                    self.pending_vectors.insert(who, vector);
                }
            }
            Control::FinalizeSlot(p) => {
                let target = self.target(&p)?;
                let purpose = self.slot(&p.caller)?.declaration.purpose;
                self.dependencies(purpose, &p.caller, target, &p.selection)?;
                let check = check_selection(
                    checks,
                    &p.caller,
                    target,
                    &p.selection,
                    request.at_unix_ms,
                    self.freshness,
                )?
                .clone();
                let s = self.slots.get_mut(&p.caller).unwrap();
                s.revision = target;
                s.selection = Some(p.selection);
                s.check = Some(check);
                if purpose == Purpose::Compose {
                    let vector = self.composition(&p.caller, target)?;
                    self.pending_vectors.insert(p.caller.clone(), vector);
                }
                // Facts (R, native IDs and real capacity) are deliberately untouched.
            }
            Control::PrepareEffect(p) => {
                let s = self.slot(&p.caller)?;
                if s.revision != p.assignment_revision {
                    return Err(Reason::RevisionConflict);
                }
                if s.unknown.is_some() && p.operation != PilotOperation::Cancel {
                    return Err(Reason::NativeUnknown);
                }
                if s.effects
                    .iter()
                    .any(|e| e.operation == p.operation && e.request_ref.id == p.request_ref.id)
                {
                    return Err(Reason::KeyConflict);
                }
                if s.effects.len() >= 16 {
                    return Err(Reason::StorageLimit);
                }
                self.effect_eligibility(&p, checks, request.at_unix_ms)?;
                self.slots.get_mut(&p.caller).unwrap().effects.push(p);
            }
            Control::MarkUnknown(p) => {
                let s = self
                    .slots
                    .get_mut(&p.caller)
                    .ok_or(Reason::BindingMismatch)?;
                if s.revision != p.assignment_revision {
                    return Err(Reason::RevisionConflict);
                }
                if !checks.is_empty() {
                    return Err(Reason::SchemaInvalid);
                }
                s.unknown = Some(p.reason);
                s.unknown_at = Some(request.at_unix_ms);
            }
            Control::RecordClaim(p) => {
                let s = self
                    .slots
                    .get_mut(&p.caller)
                    .ok_or(Reason::BindingMismatch)?;
                if s.revision != p.assignment_revision {
                    return Err(Reason::RevisionConflict);
                }
                if !checks.is_empty()
                    || p.previous_claim_ref != s.claims.last().map(|(r, _)| r.clone())
                {
                    return Err(Reason::BindingMismatch);
                }
                let record = StoredRecord {
                    kind: request.operation().into(),
                    payload: request.payload().map_err(|_| Reason::SchemaInvalid)?,
                    source_checks: vec![],
                };
                let r = reference(Domain::Record, &record).map_err(|_| Reason::SchemaInvalid)?;
                s.claims.push((r, p));
            }
        }
        Ok(())
    }
}
fn matches_pin(p: &DeclareSlot, pin: &RolePin) -> bool {
    json!(p.purpose) == pin.role.purpose
        && p.caller == pin.role.caller
        && p.owner_ref == pin.owner_ref
        && p.ticket_ref == pin.role.task_ref
        && p.ticket_revision == pin.ticket_revision
        && p.scope_ref == pin.scope_ref
        && p.profile_ref == pin.profile_ref
}

/// Runs only on NEW keys, under the short guard, after profile validation outside
/// it. Uses actual private source capabilities and the original request registry.
pub(super) fn selected_checks(
    state: &State,
    r: &Request,
    caller: &TrustedCoordinationCaller,
    validated_profile: Option<&crate::native_profile::NativeProfile>,
    response_bound: Option<&ReceiptResponseBound>,
) -> Result<Vec<SourceCheckData>, Reason> {
    selected_checks_captured(
        state,
        r,
        caller,
        validated_profile,
        response_bound,
        &mut vec![],
    )
}

pub(super) fn selected_checks_captured<'a>(
    state: &State,
    r: &Request,
    caller: &'a TrustedCoordinationCaller,
    validated_profile: Option<&crate::native_profile::NativeProfile>,
    response_bound: Option<&ReceiptResponseBound>,
    captured: &mut Vec<SelectedSources<'a>>,
) -> Result<Vec<SourceCheckData>, Reason> {
    super::semantics::dependencies(state, r, caller)?;
    let control = r.control().map_err(|_| Reason::SchemaInvalid)?;
    let (who, revision, selection, profile_ref, scope_ref) = match &control {
        Control::DeclareSlot(p) => {
            let Some(s) = &p.selection else {
                return Ok(vec![]);
            };
            // Existing linked revisions are validated by reduce; compute before callback.
            let rev = state
                .slots
                .values()
                .filter(|s| {
                    s.declaration.caller.assignment_id == p.caller.assignment_id
                        && s.declaration.caller.run_id == p.caller.run_id
                })
                .map(|s| s.revision)
                .max()
                .unwrap_or(0)
                .checked_add(1)
                .filter(|n| *n <= SAFE)
                .ok_or(Reason::SchemaInvalid)?;
            (&p.caller, rev, s, &p.profile_ref, &p.scope_ref)
        }
        Control::FinalizeSlot(p) => {
            let target = state.target(p)?;
            let s = state.slot(&p.caller)?;
            state.dependencies(s.declaration.purpose, &p.caller, target, &p.selection)?;
            (
                &p.caller,
                target,
                &p.selection,
                &s.declaration.profile_ref,
                &s.declaration.scope_ref,
            )
        }
        Control::PrepareEffect(p) => {
            let s = state.slot(&p.caller)?;
            if p.operation == PilotOperation::Admit && s.selection.is_none() {
                return Err(Reason::SelectionPending);
            }
            let profile = validated_profile.ok_or(Reason::ProfileUnqualified)?;
            if profile.profile_ref() != &json!(s.declaration.profile_ref) {
                return Err(Reason::ProfileUnqualified);
            }
            let req = profile
                .selected_request(p.operation.name(), &p.request_ref.id)
                .ok_or(Reason::BindingMismatch)?;
            crate::coordination::wire::request(req).map_err(|_| Reason::SchemaInvalid)?;
            if encode(req).map_err(|_| Reason::SchemaInvalid)?.len() > LIMIT {
                return Err(Reason::StorageLimit);
            }
            let sha = codec::structured_hash(p.operation.name(), req)
                .map_err(|_| Reason::SchemaInvalid)?;
            if req["caller"] != json!(p.caller)
                || req["operation"] != p.operation.name()
                || req["request_id"] != p.request_ref.id
                || sha != p.request_sha256
                || sha != p.request_ref.sha256
            {
                return Err(Reason::BindingMismatch);
            }
            let bound = response_bound.ok_or(Reason::ProfileUnqualified)?;
            bound
                .validate(profile, req)
                .map_err(|_| Reason::ProfileUnqualified)?;
            bound
                .preflight(profile, &r.authority_id)
                .map_err(|_| Reason::StorageLimit)?;
            match p.operation {
                PilotOperation::Reserve => {
                    if req["payload"]["purpose"] != json!(s.declaration.purpose) {
                        return Err(Reason::BindingMismatch);
                    }
                    let Some(selection) = &s.selection else {
                        return Ok(vec![]);
                    };
                    (
                        &p.caller,
                        s.revision,
                        selection,
                        &s.declaration.profile_ref,
                        &s.declaration.scope_ref,
                    )
                }
                PilotOperation::Cancel => {
                    let rec = s.facts.reservation.as_ref().ok_or(Reason::NativeUnknown)?;
                    let rr = crate::coordination::wire::receipt_ref(rec)
                        .map_err(|_| Reason::NativeUnknown)?;
                    if req["payload"]["reservation_ref"] != rr
                        || req["payload"]["execution_id"]
                            != s.facts
                                .admission
                                .as_ref()
                                .filter(|a| a["outcome"] == "admitted")
                                .map(|a| a["facts"]["execution_id"].clone())
                                .unwrap_or(Value::Null)
                    {
                        return Err(Reason::BindingMismatch);
                    }
                    return Ok(vec![]);
                }
                PilotOperation::Admit => {
                    let selection = s.selection.as_ref().ok_or(Reason::SelectionPending)?;
                    let rec = s.facts.reservation.as_ref().ok_or(Reason::NativeUnknown)?;
                    if req["payload"]["reservation_ref"]
                        != crate::coordination::wire::receipt_ref(rec)
                            .map_err(|_| Reason::NativeUnknown)?
                        || req["payload"]["assignment_revision"] != s.revision
                        || req["payload"]["context_sha256"] != selection.context_ref.sha256
                        || req["payload"]["inputs_sha256"] != selection.inputs_ref.sha256
                        || codec::structured_hash("policy", &req["payload"]["policy"])
                            .map_err(|_| Reason::BindingMismatch)?
                            != s.declaration.scope_ref.sha256
                    {
                        return Err(Reason::BindingMismatch);
                    }
                    caller
                        .host
                        .admission_consent(&p.caller, s.revision)
                        .and_then(|consent| {
                            consent.authorize(profile, req, s.revision, selection, r.at_unix_ms)
                        })
                        .map_err(|_| Reason::ProfileUnqualified)?;
                    (
                        &p.caller,
                        s.revision,
                        selection,
                        &s.declaration.profile_ref,
                        &s.declaration.scope_ref,
                    )
                }
            }
        }
        _ => return Ok(vec![]),
    };
    let selected = caller
        .host
        .sources(who, revision, r.at_unix_ms)
        .map_err(|_| Reason::SourceBlocked)?;
    captured.push(SelectedSources {
        resolver: selected.resolver,
        resolved: selected.resolved,
        check: selected.check,
    });
    caller
        .domain
        .callback(|| {
            selected
                .resolver
                .validate(selected.resolved, selected.check, r.at_unix_ms)
        })
        .map_err(|_| Reason::SourceBlocked)?;
    let manifest = selected.resolved.manifest();
    let packet = selected.resolved.packet();
    let pin = state
        .batch
        .as_ref()
        .and_then(|b| b.pins.iter().find(|p| p.role.caller == *who))
        .ok_or(Reason::Unauthorized)?;
    if packet["request"]["caller"] != json!(who)
        || packet["request"]["assignment_revision"] != revision
        || packet["request"]["purpose"] != pin.role.purpose
    {
        return Err(Reason::BindingMismatch);
    }
    if pin.role.purpose == "compose" {
        let vector = state.composition(who, revision)?;
        let mut inputs: Vec<_> = vector
            .contributions
            .iter()
            .map(|c| c.result_artifact_ref.clone())
            .collect();
        inputs.sort();
        inputs.dedup();
        if packet["contributor_refs"] != json!(inputs) {
            return Err(Reason::DependencyBlocked);
        }
    }
    if pin.role.purpose == "verify"
        && packet["candidate_ref"]
            != json!(selection.candidate.as_ref().map(|c| &c.result_artifact_ref))
    {
        return Err(Reason::DependencyBlocked);
    }
    if pin.role.purpose == "verify" {
        let context: Value = serde_json::from_str(
            packet["context_utf8"]
                .as_str()
                .ok_or(Reason::BindingMismatch)?,
        )
        .map_err(|_| Reason::BindingMismatch)?;
        super::semantics::verifier_context(
            state,
            state.candidate.as_ref().ok_or(Reason::DependencyBlocked)?,
            &context,
        )?;
    }
    if manifest["caller"] != json!(who)
        || manifest["assignment_revision"] != revision
        || manifest["selection_basis_ref"] != json!(pin.role.source_constraints_ref)
        || manifest["packet_ref"] != json!(selection.packet_ref)
        || *selected.resolved.manifest_ref() != selection.source_manifest_ref
        || manifest["policy_sha256"] != scope_ref.sha256
        || packet["context_sha256"] != selection.context_ref.sha256
        || packet["inputs_sha256"] != selection.inputs_ref.sha256
    {
        return Err(Reason::BindingMismatch);
    }
    let profile = validated_profile.ok_or(Reason::ProfileUnqualified)?;
    if profile.profile_ref() != &json!(profile_ref) {
        return Err(Reason::ProfileUnqualified);
    }
    let check: SourceCheckData =
        serde_json::from_value(selected.check.data().clone()).map_err(|_| Reason::SourceBlocked)?;
    check.validate().map_err(|_| Reason::SourceBlocked)?;
    if reference(Domain::SourceCheck, &check).map_err(|_| Reason::SourceBlocked)?
        != *selected.check.reference()
    {
        return Err(Reason::SourceBlocked);
    }
    super::semantics::preflight_control(state, r, &check, caller)?;
    Ok(vec![check])
}
