//! Import DATA is replayed only from causally confirmed, host-owned journal frames.
//! Live entry requires the verifier's opaque capability, never these record parsers.
use super::{reducer::State, trust::*, types::*, *};
use crate::native_delivery::WireData;
use crate::{
    coordination::wire,
    native_profile::{NativeProfile, VerifiedNativeEvidence},
};
use serde_json::{Value, json};

impl EvidenceRecord {
    fn key(&self) -> crate::Result<ExactRef> {
        let mut key = json!({"kind":self.kind,"origin":self.origin,"profile_ref":self.profile_ref,
            "store_binding_ref":self.store_binding_ref,"source_manifest_ref":self.source_manifest_ref,"selector":self.selector});
        match self.kind.as_str() {
            "receipt" => {
                key["request_ref"] = json!(self.request_ref);
                key["receipt"] = json!(self.receipt);
            }
            "observation" => {
                let mut facts = self
                    .observation
                    .clone()
                    .ok_or(crate::Error("import_observation"))?;
                facts
                    .as_object_mut()
                    .ok_or(crate::Error("import_observation"))?
                    .remove("observed_at_unix_ms");
                key["observation_facts"] = facts;
            }
            "result" => {
                key["seal"] = json!(self.seal);
                key["result_artifact_ref"] = json!(self.result_artifact_ref);
                let o = self
                    .observation
                    .as_ref()
                    .ok_or(crate::Error("import_observation"))?;
                let mut binding = serde_json::Map::new();
                for k in [
                    "contract",
                    "caller",
                    "reservation_ref",
                    "admission_ref",
                    "native_session_id",
                    "native_task_id",
                    "execution_id",
                    "local_termination",
                    "terminal_cause",
                    "result_ref",
                ] {
                    require(!o[k].is_null(), "import_terminal_binding")?;
                    binding.insert(k.into(), o[k].clone());
                }
                key["terminal_binding"] = Value::Object(binding);
            }
            _ => return Err(crate::Error("import_kind")),
        }
        reference(Domain::ProofKey, &key)
    }
}

pub(super) fn validate_record(r: &Request, record: &StoredRecord) -> crate::Result<()> {
    if r.control.semantic() {
        return super::semantics::validate_record(r, record);
    }
    require(
        record.kind == r.operation() && record.source_checks.len() <= 16,
        "import_record",
    )?;
    let Control::ImportNative(p) = &r.control else {
        return require(record.payload == r.payload()?, "control_record");
    };
    require(record.source_checks.is_empty(), "import_checks")?;
    let e: EvidenceRecord = serde_json::from_value(record.payload.clone())?;
    e.profile_ref.validate()?;
    e.store_binding_ref.validate()?;
    if let Some(reference) = &e.request_ref {
        reference.validate()?;
    }
    if let Some(reference) = &e.result_artifact_ref {
        reference.validate()?;
    }
    if let Some(s) = &e.source_manifest_ref {
        s.validate()?;
    }
    require(
        e.origin != Origin::Unestablished
            && e.verified_at_unix_ms <= SAFE
            && e.profile_ref == p.header.profile_ref
            && e.source_manifest_ref == p.header.source_manifest_ref
            && e.selector == p.proof_selector
            && e.kind == e.selector["kind"]
            && e.key()? == p.proof_key_ref,
        "import_binding",
    )?;
    crate::native_profile::ProofSelector::decode(&encode(&e.selector)?)?;
    let who = if e.kind == "receipt" {
        &e.selector["request"]["caller"]
    } else {
        &e.selector["selector"]["caller"]
    };
    require(*who == json!(p.header.caller), "import_caller")?;
    match e.kind.as_str() {
        "receipt" => {
            let receipt = e.receipt.as_ref().ok_or(crate::Error("import_receipt"))?;
            wire::pair(&e.selector["request"], receipt)?;
            let request = &e.selector["request"];
            require(
                json!(e.request_ref)
                    == json!({"id":request["request_id"],
                "sha256":codec::structured_hash(request["operation"].as_str().unwrap(), request)?})
                    && e.seal.is_none()
                    && e.result_artifact_ref.is_none(),
                "import_receipt",
            )?;
            // Lookup observation is audit-only, including a possibly later seal Ref.
            if let Some(o) = &e.observation {
                observation_schema(o)?;
                require(
                    o["caller"] == json!(p.header.caller)
                        && o["authority_revision"].as_u64()
                            >= receipt["authority_revision"].as_u64(),
                    "import_audit_binding",
                )?;
                for k in ["native_session_id", "native_task_id", "execution_id"] {
                    require(
                        receipt["facts"][k].is_null() || o[k] == receipt["facts"][k],
                        "import_audit_identity",
                    )?;
                }
            }
        }
        "observation" => {
            require(
                e.request_ref.is_none()
                    && e.receipt.is_none()
                    && e.seal.is_none()
                    && e.result_artifact_ref.is_none(),
                "import_observation",
            )?;
            observation_schema(
                e.observation
                    .as_ref()
                    .ok_or(crate::Error("import_observation"))?,
            )?;
        }
        "result" => {
            require(
                e.request_ref.is_none() && e.receipt.is_none(),
                "import_result",
            )?;
            let seal = e.seal.as_ref().ok_or(crate::Error("import_seal"))?;
            wire::seal(seal)?;
            require(
                json!(e.result_artifact_ref)
                    == json!({"id":seal["result"]["id"],"sha256":seal["result"]["sha256"]}),
                "import_artifact",
            )?;
            wire::observation(
                e.observation
                    .as_ref()
                    .ok_or(crate::Error("import_observation"))?,
                Some(seal),
            )?;
        }
        _ => return Err(crate::Error("import_kind")),
    }
    Ok(())
}

// Observation proofs intentionally do not retain a seal. Validate their closed
// shape here; the live verifier validates the actual seal/raw ownership. Replay
// checks the seal cross-binding as soon as either import order supplies it.
fn observation_schema(o: &Value) -> crate::Result<()> {
    if o["result_ref"].is_null() {
        return wire::observation(o, None);
    }
    let mut structural = o.clone();
    require(
        o["local_termination"] == "observed" && !o["execution_id"].is_null(),
        "import_result_observation",
    )?;
    crate::coordination::codec::exact_ref(&o["result_ref"])?;
    structural["result_ref"] = Value::Null;
    if o["state"] == "result_available" {
        structural["state"] = json!("failed");
    }
    wire::observation(&structural, None)
}

pub(super) fn validate_verified(
    r: &Request,
    evidence: &VerifiedNativeEvidence,
    profile: &NativeProfile,
    caller: &TrustedCoordinationCaller,
) -> Result<(), Reason> {
    validate_verified_access(
        r,
        evidence,
        profile,
        super::authority_callbacks::NativeAccess::ordinary(caller),
    )
}
pub(super) fn validate_verified_access(
    r: &Request,
    evidence: &VerifiedNativeEvidence,
    profile: &NativeProfile,
    access: super::authority_callbacks::NativeAccess<'_>,
) -> Result<(), Reason> {
    let caller = access.caller;
    let Control::ImportNative(p) = &r.control else {
        return Err(Reason::Unauthorized);
    };
    let record = StoredRecord {
        kind: "import_native".into(),
        payload: evidence.record().clone(),
        source_checks: vec![],
    };
    validate_record(r, &record).map_err(|_| Reason::BindingMismatch)?;
    if evidence.proof_key_ref() != &json!(p.proof_key_ref)
        || profile.profile_ref() != &json!(p.header.profile_ref)
        || profile.store_binding().authority_id != caller.authority
        || profile.store_binding().workspace_binding != caller.workspace
        || evidence.record()["store_binding_ref"] != json!(profile.data().store_binding_ref)
        || !access
            .import_profile(p)
            .is_ok_and(|selected| std::ptr::eq(selected, profile))
    {
        return Err(Reason::ProfileUnqualified);
    }
    Ok(())
}

pub(super) fn reduce_record(
    state: &mut State,
    request: &Request,
    record: &StoredRecord,
    caller: &TrustedCoordinationCaller,
) -> Result<(), Reason> {
    reduce_record_selected(state, request, record, &caller.batches)
}

pub(super) fn reduce_record_selected(
    state: &mut State,
    request: &Request,
    record: &StoredRecord,
    batches: &[SelectedBatchAuthority],
) -> Result<(), Reason> {
    if request.control.semantic() {
        return super::semantics::reduce(state, request, record);
    }
    let Control::ImportNative(p) = &request.control else {
        return state.reduce_selected(request, &record.source_checks, batches);
    };
    validate_record(request, record).map_err(|_| Reason::BindingMismatch)?;
    let e: EvidenceRecord =
        serde_json::from_value(record.payload.clone()).map_err(|_| Reason::SchemaInvalid)?;
    if state
        .batch
        .as_ref()
        .is_none_or(|b| !b.pins.iter().any(|pin| pin.role.caller == p.header.caller))
    {
        return Err(Reason::BindingMismatch);
    }
    let s = state
        .slots
        .get_mut(&p.header.caller)
        .ok_or(Reason::BindingMismatch)?;
    if s.revision != p.header.assignment_revision
        || s.declaration.profile_ref != p.header.profile_ref
        || s.selection.as_ref().map(|s| &s.source_manifest_ref)
            != p.header.source_manifest_ref.as_ref()
    {
        return Err(Reason::BindingMismatch);
    }
    if p.header.source_manifest_ref.is_none()
        && (s.selection.is_some()
            || s.facts
                .admission
                .as_ref()
                .is_some_and(|r| r["outcome"] == "admitted")
            || e.observation
                .as_ref()
                .is_some_and(|o| !o["admission_ref"].is_null()))
    {
        return Err(Reason::SelectionPending);
    }
    if s.facts.origin != Origin::Unestablished && s.facts.origin != e.origin {
        return Err(Reason::BindingMismatch);
    }
    let mut facts = s.facts.clone();
    if facts
        .store_binding_ref
        .as_ref()
        .is_some_and(|r| *r != e.store_binding_ref)
    {
        return Err(Reason::BindingMismatch);
    }
    facts.store_binding_ref = Some(e.store_binding_ref.clone());
    if let Some(receipt) = &e.receipt {
        let operation = e.selector["request"]["operation"]
            .as_str()
            .ok_or(Reason::BindingMismatch)?;
        let rr = e.request_ref.as_ref().ok_or(Reason::BindingMismatch)?;
        if !s
            .effects
            .iter()
            .any(|p| p.operation.name() == operation && p.request_ref == *rr)
        {
            return Err(Reason::BindingMismatch);
        }
        let req = &e.selector["request"];
        if operation == "reserve" && req["payload"]["purpose"] != json!(s.declaration.purpose) {
            return Err(Reason::BindingMismatch);
        }
        if operation == "admit" {
            let selection = s.selection.as_ref().ok_or(Reason::SelectionPending)?;
            if req["payload"]["assignment_revision"] != s.revision
                || req["payload"]["context_sha256"] != selection.context_ref.sha256
                || req["payload"]["inputs_sha256"] != selection.inputs_ref.sha256
                || codec::structured_hash("policy", &req["payload"]["policy"])
                    .map_err(|_| Reason::BindingMismatch)?
                    != s.declaration.scope_ref.sha256
            {
                return Err(Reason::BindingMismatch);
            }
            if receipt["outcome"] == "admitted" {
                if facts
                    .admission_request
                    .as_ref()
                    .is_some_and(|old| old != req)
                {
                    return Err(Reason::BindingMismatch);
                }
                facts.admission_request = Some(req.clone());
            }
        }
        for old in &facts.receipts {
            for k in [
                "native_session_id",
                "native_task_id",
                "execution_id",
                "reservation_ref",
                "admission_ref",
            ] {
                if !old["facts"][k].is_null()
                    && !receipt["facts"][k].is_null()
                    && old["facts"][k] != receipt["facts"][k]
                {
                    return Err(Reason::BindingMismatch);
                }
            }
        }
        if let Some(old) = &facts.observation {
            for k in ["native_session_id", "native_task_id", "execution_id"] {
                if !receipt["facts"][k].is_null()
                    && !old[k].is_null()
                    && old[k] != receipt["facts"][k]
                {
                    return Err(Reason::BindingMismatch);
                }
            }
            let binding = match operation {
                "reserve" if receipt["outcome"] == "reserved" => Some("reservation_ref"),
                "admit" if receipt["outcome"] == "admitted" => Some("admission_ref"),
                "cancel" if receipt["outcome"] == "cancel_acknowledged" => Some("cancellation_ref"),
                _ => None,
            };
            if let Some(field) = binding {
                if !old[field].is_null()
                    && old[field]
                        != wire::receipt_ref(receipt).map_err(|_| Reason::BindingMismatch)?
                {
                    return Err(Reason::BindingMismatch);
                }
                if field == "admission_ref"
                    && old[field].is_null()
                    && matches!(
                        old["state"].as_str(),
                        Some("failed" | "terminated" | "result_available")
                    )
                {
                    return Err(Reason::BindingMismatch);
                }
            }
        }
        if let Some(old) = facts.receipts.iter().find(|old| {
            old["operation"] == receipt["operation"] && old["request_id"] == receipt["request_id"]
        }) {
            if old != receipt {
                return Err(Reason::KeyConflict);
            }
        } else {
            facts.receipts.push(receipt.clone());
        }
        let target = match operation {
            "reserve" => &mut facts.reservation,
            "admit" => &mut facts.admission,
            "cancel" => &mut facts.cancellation,
            _ => return Err(Reason::BindingMismatch),
        };
        // Rejections contribute floors but cannot erase a successful immutable decision.
        if target.as_ref().is_none_or(|r| r["outcome"] == "rejected") {
            *target = Some(receipt.clone());
        } else if receipt["outcome"] != "rejected" && target.as_ref() != Some(receipt) {
            return Err(Reason::BindingMismatch);
        }
    }
    if e.kind != "receipt" {
        let o = e.observation.as_ref().ok_or(Reason::BindingMismatch)?;
        if o["caller"] != json!(p.header.caller)
            || o["reservation_ref"] != e.selector["selector"]["reservation_ref"]
            || facts
                .receipts
                .iter()
                .any(|r| o["authority_revision"].as_u64() < r["authority_revision"].as_u64())
        {
            return Err(Reason::NativeUnknown);
        }
        if !o["admission_ref"].is_null()
            && !s.effects.iter().any(|p| {
                p.operation == PilotOperation::Admit
                    && json!(p.request_ref.id) == o["admission_ref"]["id"]
            })
        {
            return Err(Reason::BindingMismatch);
        }
        for (r, outcome, field) in [
            (&facts.reservation, "reserved", "reservation_ref"),
            (&facts.admission, "admitted", "admission_ref"),
            (
                &facts.cancellation,
                "cancel_acknowledged",
                "cancellation_ref",
            ),
        ] {
            if let Some(r) = r.as_ref().filter(|r| r["outcome"] == outcome) {
                if o[field] != wire::receipt_ref(r).map_err(|_| Reason::BindingMismatch)? {
                    return Err(Reason::BindingMismatch);
                }
                for k in ["native_session_id", "native_task_id", "execution_id"] {
                    if !r["facts"][k].is_null() && o[k] != r["facts"][k] {
                        return Err(Reason::BindingMismatch);
                    }
                }
            }
        }
        if let Some(old) = &facts.observation {
            reconcile(old, o)?;
        }
        if let Some(seal) = e.seal.as_ref().or(facts.seal.as_ref()) {
            if facts.seal.as_ref().is_some_and(|old| old != seal) {
                return Err(Reason::BindingMismatch);
            }
            wire::observation(o, Some(seal)).map_err(|_| Reason::BindingMismatch)?;
            if let Some(old) = &facts.observation {
                wire::terminal_seal_consistency(old, seal).map_err(|_| Reason::BindingMismatch)?;
            }
            let selection = s.selection.as_ref().ok_or(Reason::SelectionPending)?;
            if seal["context_sha256"] != selection.context_ref.sha256
                || seal["inputs_sha256"] != selection.inputs_ref.sha256
                || seal["policy_sha256"] != s.declaration.scope_ref.sha256
                || !s.effects.iter().any(|p| {
                    p.operation == PilotOperation::Admit
                        && json!(p.request_ref.id) == seal["admission_ref"]["id"]
                        && json!(p.request_sha256) == seal["request_sha256"]
                })
            {
                return Err(Reason::BindingMismatch);
            }
            facts.seal = Some(seal.clone());
        }
        facts.observation = Some(o.clone());
    }
    facts.origin = e.origin;
    s.facts = facts;
    if e.kind != "receipt"
        && s.facts.observation.as_ref().is_some_and(|o| {
            matches!(
                o["state"].as_str(),
                Some("result_available" | "failed" | "terminated")
            ) && matches!(
                o["local_termination"].as_str(),
                Some("observed" | "observed_no_execution")
            ) && s.unknown_at.is_none_or(|at| {
                o["observed_at_unix_ms"]
                    .as_u64()
                    .is_some_and(|observed| observed >= at)
            })
        })
    {
        s.unknown = None;
        s.unknown_at = None;
    }
    if e.kind == "result" && s.declaration.purpose == Purpose::Compose {
        let vector = state
            .pending_vectors
            .get(&p.header.caller)
            .ok_or(Reason::DependencyBlocked)?
            .clone();
        if vector.composer_revision != p.header.assignment_revision {
            return Err(Reason::BindingMismatch);
        }
        state.candidate = Some(super::semantics::binding(state, &p.header.caller)?);
        state.consumed_vector = Some(vector);
    }
    Ok(())
}

/// Immutable registry lookup only, after native re-verification outside the
/// guard. ProfileData does not hash attempt selection: bind the actual selected
/// R/B request and provider/context/policy bytes to the prepared operation.
pub(super) fn validate_operation_profile(
    state: &State,
    r: &Request,
    evidence: &VerifiedNativeEvidence,
    profile: &NativeProfile,
) -> Result<(), Reason> {
    let Control::ImportNative(p) = &r.control else {
        return Err(Reason::Unauthorized);
    };
    let e = evidence.record();
    if e["kind"] == "receipt" {
        return Ok(());
    }
    let slot = state.slot(&p.header.caller)?;
    let o = &e["observation"];
    let operation = if o["admission_ref"].is_null() {
        PilotOperation::Reserve
    } else {
        PilotOperation::Admit
    };
    if !slot
        .effects
        .iter()
        .filter(|p| p.operation == operation)
        .any(|effect| {
            if operation == PilotOperation::Admit
                && o["admission_ref"]["id"] != effect.request_ref.id
            {
                return false;
            }
            profile
                .selected_request(operation.name(), &effect.request_ref.id)
                .is_some_and(|request| {
                    request["caller"] == json!(p.header.caller)
                        && codec::structured_hash(operation.name(), request)
                            .is_ok_and(|sha| sha == effect.request_sha256)
                })
        })
    {
        return Err(Reason::BindingMismatch);
    }
    Ok(())
}

fn reconcile(old: &Value, new: &Value) -> Result<(), Reason> {
    if new["authority_revision"].as_u64() < old["authority_revision"].as_u64()
        || new["observed_at_unix_ms"].as_u64() < old["observed_at_unix_ms"].as_u64()
    {
        return Err(Reason::NativeUnknown);
    }
    if old["authority_revision"] == new["authority_revision"] {
        let mut a = old.clone();
        let mut b = new.clone();
        a.as_object_mut().unwrap().remove("observed_at_unix_ms");
        b.as_object_mut().unwrap().remove("observed_at_unix_ms");
        if a != b {
            return Err(Reason::BindingMismatch);
        }
    }
    for k in [
        "caller",
        "reservation_ref",
        "native_session_id",
        "native_task_id",
        "admission_ref",
        "execution_id",
        "cancellation_ref",
        "result_ref",
    ] {
        if !old[k].is_null() && old[k] != new[k] {
            return Err(Reason::BindingMismatch);
        }
    }
    if old["local_termination"] != "not_observed"
        && old["local_termination"] != new["local_termination"]
    {
        return Err(Reason::BindingMismatch);
    }
    if matches!(
        old["state"].as_str(),
        Some("failed" | "terminated" | "result_available")
    ) && (old["terminal_cause"] != new["terminal_cause"]
        || old["admission_ref"] != new["admission_ref"]
        || old["execution_id"] != new["execution_id"]
        || (old["state"] != new["state"] && new["state"] != "result_available"))
    {
        return Err(Reason::BindingMismatch);
    }
    Ok(())
}

pub(super) fn materialize(
    caller: &TrustedCoordinationCaller,
    guard: &crate::storage::WorkspaceGuard,
    h: &super::store::History,
    control: &Control,
    evidence: &VerifiedNativeEvidence,
    io: &impl crate::storage::EvidenceIo,
) -> NativeResult<*const std::cell::RefCell<crate::native_sources::artifacts::ArtifactStore>> {
    let domain = caller.admit_native()?;
    let Control::ImportNative(p) = control else {
        return Err(Error::new(Reason::Unauthorized));
    };
    let slot = h.state.slot(&p.header.caller).map_err(Error::new)?;
    if !slot
        .effects
        .iter()
        .any(|e| e.operation == PilotOperation::Admit)
    {
        return Err(Error::new(Reason::StorageLimit));
    }
    let store = caller
        .host
        .result_store(&p.header)
        .map_err(|_| Error::new(Reason::StorageUncertain))?;
    let selected_store = std::ptr::from_ref(store);
    let reference: ExactRef =
        serde_json::from_value(evidence.record()["result_artifact_ref"].clone())
            .map_err(|_| Error::new(Reason::BindingMismatch))?;
    let mut store = store
        .try_borrow_mut()
        .map_err(|_| Error::new(Reason::StorageUncertain))?;
    store
        .require_scope(caller.domain.raw_pin())
        .map_err(|_| Error::new(Reason::Unauthorized))?;
    store
        .require_budget(&caller.budget)
        .map_err(|_| Error::new(Reason::StorageUncertain))?;
    let bytes = evidence.result_bytes().unwrap();
    let result = if store.published(&reference) {
        store.confirm_owned_with(guard, &reference, bytes, io)
    } else {
        let mut reservation = caller
            .budget
            .claim_metadata(guard, bytes.len(), 0)
            .map_err(|_| Error::new(Reason::StorageLimit))?;
        store.materialize_reserved_with(guard, &reference, bytes, &mut reservation, io)
    };
    let (_, delivery) = result.map_err(|_| Error::new(Reason::StorageUncertain))?;
    if delivery != crate::storage::Delivery::Committed {
        return Err(Error::new(Reason::StorageUncertain));
    }
    store
        .require_scope(caller.domain.raw_pin())
        .map_err(|_| Error::new(Reason::Unauthorized))?;
    store
        .require_budget(&caller.budget)
        .map_err(|_| Error::new(Reason::StorageUncertain))?;
    domain
        .check()
        .map_err(|_| Error::new(Reason::Unauthorized))?;
    Ok(selected_store)
}

fn operation_binding<'a>(
    r: &'a Request,
    record: &StoredRecord,
) -> Option<(&'a crate::native_delivery::wire::Caller, String, String)> {
    let Control::ImportNative(p) = &r.control else {
        return None;
    };
    let selector = &p.proof_selector;
    if selector["kind"] == "receipt" {
        Some((
            &p.header.caller,
            selector["request"]["operation"].as_str()?.into(),
            selector["request"]["request_id"].as_str()?.into(),
        ))
    } else {
        let op = if record.payload["observation"]["admission_ref"].is_null() {
            "reserve"
        } else {
            "admit"
        };
        let key = if op == "admit" {
            record.payload["observation"]["admission_ref"]["id"]
                .as_str()?
                .into()
        } else {
            String::new()
        };
        Some((&p.header.caller, op.into(), key))
    }
}

pub(super) fn check_headroom(
    h: &super::store::History,
    r: &Request,
    record: &StoredRecord,
    pair_bytes: usize,
) -> NativeResult<()> {
    let (who, op, key) =
        operation_binding(r, record).ok_or_else(|| Error::new(Reason::BindingMismatch))?;
    let slot = h.state.slot(who).map_err(Error::new)?;
    let effect = slot
        .effects
        .iter()
        .find(|e| e.operation.name() == op && (key.is_empty() || e.request_ref.id == key))
        .ok_or_else(|| Error::new(Reason::BindingMismatch))?;
    let mut frames = 2;
    let mut bytes = pair_bytes;
    for entry in h.entries.values() {
        let old = entry.stage.request.as_ref().unwrap();
        let rec = entry.stage.record.as_ref().unwrap();
        if let Some((c, operation, request_key)) = operation_binding(old, rec)
            && c == who
            && operation == op
            && (request_key.is_empty() || request_key == effect.request_ref.id)
        {
            frames += 2;
            bytes += entry.stage_bytes.len()
                + encode(&super::store::confirmation(entry))
                    .map_err(|_| Error::new(Reason::AuthorityCorrupt))?
                    .len();
        }
    }
    if frames > 8 || bytes > 2 * MIB {
        return Err(Error::new(Reason::StorageLimit));
    }
    Ok(())
}
