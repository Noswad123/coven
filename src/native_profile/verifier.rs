use super::{trust::ReadOperation, *};
use crate::coordination::{codec, wire};
use serde_json::json;
use std::collections::BTreeMap;

/// Closed, untrusted selector. Parsing it grants no read authority or provenance.
/// There is no conversion from a receipt, codec DTO, or fixture receiver.
pub struct ProofSelector {
    data: Value,
}
impl ProofSelector {
    pub fn decode(raw: &[u8]) -> Result<Self> {
        let data = crate::native_delivery::parse_json(raw)?;
        match data["kind"].as_str() {
            Some("receipt") => {
                fields(&data, "kind request")?;
                wire::request(&data["request"])?;
            }
            Some("observation" | "result") => {
                fields(&data, "kind selector")?;
                let s = &data["selector"];
                fields(s, "contract caller reservation_ref")?;
                require(s["contract"] == codec::CONTRACT, "native_profile_contract")?;
                wire::caller(&s["caller"])?;
                // Reuse the pilot validator without inventing a second Ref grammar.
                let probe = json!({"contract":codec::CONTRACT,"operation":"cancel","caller":s["caller"],
                    "request_id":"selector-validation","payload":{"reservation_ref":s["reservation_ref"],"execution_id":null}});
                wire::request(&probe)?;
            }
            _ => return Err(crate::Error("native_profile_selector_kind")),
        }
        Ok(Self { data })
    }
    pub fn data(&self) -> &Value {
        &self.data
    }
}

/// An ephemeral, re-verifiable capability, not a serialized credential. No Clone,
/// Deserialize, public constructor, or generic data-to-proof conversion exists.
///
/// ```compile_fail
/// use coven::native_profile::VerifiedNativeEvidence;
/// let _: VerifiedNativeEvidence = serde_json::from_str("{}").unwrap();
/// ```
///
/// ```compile_fail
/// use coven::native_profile::NativeProfile;
/// let _ = NativeProfile::from(serde_json::json!({"mode":"operator_native"}));
/// ```
pub struct VerifiedNativeEvidence {
    record: Value,
    proof_key_ref: Value,
    result: Option<Vec<u8>>,
}
impl VerifiedNativeEvidence {
    /// Retained DATA, including only transcript metadata, never its body.
    pub fn record(&self) -> &Value {
        &self.record
    }
    pub fn proof_key_ref(&self) -> &Value {
        &self.proof_key_ref
    }
    /// Exact result bytes only. This does not publish/adopt an artifact or accept it.
    pub fn result_bytes(&self) -> Option<&[u8]> {
        self.result.as_deref()
    }
}

#[derive(Default)]
#[cfg_attr(test, derive(Clone, Debug, PartialEq, Eq))]
pub(super) struct History {
    pub(super) receipts: BTreeMap<String, Value>,
    observation: Option<Value>,
    seal: Option<Value>,
}

fn facts(o: &Value) -> Value {
    let mut v = o.clone();
    v.as_object_mut().unwrap().remove("observed_at_unix_ms");
    v
}
fn terminal(o: &Value) -> bool {
    matches!(
        o["state"].as_str(),
        Some("result_available" | "failed" | "terminated")
    )
}
fn terminal_binding(o: &Value) -> Value {
    let mut v = serde_json::Map::new();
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
        v.insert(k.into(), o[k].clone());
    }
    Value::Object(v)
}
fn reconcile(old: &Value, new: &Value) -> Result<()> {
    let a = old["authority_revision"].as_u64().unwrap();
    let b = new["authority_revision"].as_u64().unwrap();
    require(
        b >= a && new["observed_at_unix_ms"].as_u64() >= old["observed_at_unix_ms"].as_u64(),
        "native_profile_observation_regression",
    )?;
    if a == b {
        require(
            facts(old) == facts(new),
            "native_profile_same_revision_conflict",
        )?;
    }
    for k in [
        "caller",
        "reservation_ref",
        "native_session_id",
        "native_task_id",
    ] {
        require(old[k] == new[k], "native_profile_native_identity")?;
    }
    for k in [
        "admission_ref",
        "execution_id",
        "result_ref",
        "cancellation_ref",
    ] {
        if !old[k].is_null() {
            require(old[k] == new[k], "native_profile_immutable_binding")?;
        }
    }
    if old["local_termination"] != "not_observed" {
        require(
            old["local_termination"] == new["local_termination"],
            "native_profile_terminal_changed",
        )?;
    }
    if terminal(old) {
        require(
            (new["state"] == old["state"] || new["state"] == "result_available")
                && old["terminal_cause"] == new["terminal_cause"],
            "native_profile_terminal_changed",
        )?;
        for k in ["admission_ref", "execution_id"] {
            require(old[k] == new[k], "native_profile_terminal_changed")?;
        }
    }
    Ok(())
}

fn lookup_selector(request: &Value) -> Value {
    json!({"contract":codec::CONTRACT,"caller":request["caller"],
        "target_operation":request["operation"],"request_id":request["request_id"]})
}

/// Stateless service; retained floors belong to the selected profile. Native I/O
/// takes no workspace guard. The mutex only serializes this profile's verification.
pub struct NativeVerifier;
impl NativeVerifier {
    pub fn verify(
        &self,
        profile: &NativeProfile,
        proof: ProofSelector,
        verified_at_unix_ms: u64,
    ) -> Result<VerifiedNativeEvidence> {
        require(
            verified_at_unix_ms <= 9_007_199_254_740_991,
            "native_profile_time",
        )?;
        let mut history = profile
            .history
            .lock()
            .map_err(|_| crate::Error("native_profile_poisoned"))?;
        profile.check()?;
        let selected = &profile.attempt;
        let caller = &selected.reserve["caller"];
        let selector = &proof.data;
        let request = &selector["request"];
        let requests: Vec<_> = std::iter::once(&selected.reserve)
            .chain(selected.admit.iter())
            .chain(&selected.cancellations)
            .collect();
        if selector["kind"] == "receipt" {
            require(
                requests.contains(&request),
                "native_profile_unselected_request",
            )?;
        } else {
            require(
                selector["selector"]["caller"] == *caller,
                "native_profile_unselected_caller",
            )?;
            if let Some(admit) = &selected.admit {
                require(
                    selector["selector"]["reservation_ref"] == admit["payload"]["reservation_ref"],
                    "native_profile_unselected_reservation",
                )?;
            }
        }

        // Fetch original keys, including retained rejections, rather than accepting
        // a worker-supplied R/B or inferring ownership from identical result bytes.
        let mut lookups = Vec::new();
        for r in &requests {
            let response = profile.read(ReadOperation::Lookup, &lookup_selector(r))?;
            require(
                response["outcome"] == "found",
                "native_profile_receipt_unavailable",
            )?;
            wire::pair(r, &response["receipt"])?;
            let key = codec::structured_hash(r["operation"].as_str().unwrap(), r)?;
            if let Some(old) = history.receipts.get(&key) {
                require(
                    *old == response["receipt"],
                    "native_profile_receipt_changed",
                )?;
            }
            lookups.push((key, response));
        }
        let reservation = &lookups[0].1;
        let reserved = reservation["receipt"]["outcome"] == "reserved";
        require(
            reserved || (selected.admit.is_none() && selected.cancellations.is_empty()),
            "native_profile_no_reservation",
        )?;
        let reservation_ref = wire::receipt_ref(&reservation["receipt"])?;
        let admitted_receipt = selected.admit.as_ref().and_then(|_| {
            let receipt = &lookups[1].1["receipt"];
            (receipt["outcome"] == "admitted").then_some(receipt)
        });
        if let Some(admit) = admitted_receipt {
            require(
                admit["authority_revision"].as_u64()
                    > reservation["receipt"]["authority_revision"].as_u64(),
                "native_profile_admission_causality",
            )?;
        }
        for (_, lookup) in &lookups {
            let cancel = &lookup["receipt"];
            if cancel["outcome"] == "cancel_acknowledged" {
                require(
                    cancel["authority_revision"].as_u64()
                        > reservation["receipt"]["authority_revision"].as_u64(),
                    "native_profile_cancellation_causality",
                )?;
                if !cancel["facts"]["execution_id"].is_null() {
                    let admit = admitted_receipt
                        .ok_or(crate::Error("native_profile_cancellation_causality"))?;
                    require(
                        cancel["facts"]["execution_id"] == admit["facts"]["execution_id"]
                            && cancel["authority_revision"].as_u64()
                                > admit["authority_revision"].as_u64(),
                        "native_profile_cancellation_causality",
                    )?;
                }
            }
        }
        let read_selector =
            json!({"contract":codec::CONTRACT,"caller":caller,"reservation_ref":reservation_ref});
        if selector["kind"] != "receipt" {
            require(
                reserved && selector["selector"] == read_selector,
                "native_profile_unselected_reservation",
            )?;
        }
        let mut seal = None;
        let mut observation = None;
        let mut result_bytes = None;
        if reserved {
            let response = profile.read(ReadOperation::Result, &read_selector)?;
            require(
                response["outcome"] != "not_found",
                "native_profile_observation_unavailable",
            )?;
            if response["outcome"] == "available" {
                seal = Some(response["seal"].clone());
            }
            wire::read_response(&response, true, seal.as_ref())?;
            observation = Some(response["observation"].clone());
            if selector["kind"] == "observation" {
                let inspected = profile.read(ReadOperation::Inspect, &read_selector)?;
                wire::read_response(&inspected, false, seal.as_ref())?;
                require(
                    inspected["outcome"] == "found",
                    "native_profile_observation_unavailable",
                )?;
                reconcile(observation.as_ref().unwrap(), &inspected["observation"])?;
                observation = Some(inspected["observation"].clone());
            }
            let o = observation.as_ref().unwrap();
            require(
                o["observed_at_unix_ms"]
                    .as_u64()
                    .is_some_and(|t| t <= verified_at_unix_ms),
                "native_profile_future_observation",
            )?;
            if selector["kind"] != "receipt" && !o["cancellation_ref"].is_null() {
                require(
                    lookups.iter().any(|(_, l)| {
                        l["receipt"]["outcome"] == "cancel_acknowledged"
                            && l["receipt_ref"] == o["cancellation_ref"]
                    }),
                    "native_profile_unselected_cancellation",
                )?;
            }
            for k in ["native_session_id", "native_task_id"] {
                require(
                    o[k] == reservation["receipt"]["facts"][k],
                    "native_profile_reservation_identity",
                )?;
            }
            let admitted = selected
                .admit
                .as_ref()
                .filter(|_| lookups[1].1["receipt"]["outcome"] == "admitted");
            if let Some(a) = admitted {
                let rec = &lookups[1].1["receipt"];
                require(
                    a["payload"]["reservation_ref"] == reservation_ref
                        && o["admission_ref"] == wire::receipt_ref(rec)?,
                    "native_profile_admission_ref",
                )?;
                for k in ["native_session_id", "native_task_id", "execution_id"] {
                    require(o[k] == rec["facts"][k], "native_profile_admission_identity")?;
                }
                if let Some(s) = &seal {
                    require(
                        s["request_sha256"] == codec::structured_hash("admit", a)?
                            && s["policy_sha256"]
                                == codec::structured_hash("policy", &a["payload"]["policy"])?
                            && s["context_sha256"] == a["payload"]["context_sha256"]
                            && s["inputs_sha256"] == a["payload"]["inputs_sha256"],
                        "native_profile_seal_admission",
                    )?;
                }
            } else if selector["kind"] != "receipt" {
                require(
                    o["admission_ref"].is_null() && o["execution_id"].is_null() && seal.is_none(),
                    "native_profile_unselected_admission",
                )?;
            }
            for (_, l) in &lookups {
                wire::lookup(l, seal.as_ref())?;
                if !l["current"].is_null() {
                    reconcile(&l["current"], o)?;
                }
                require(
                    o["authority_revision"].as_u64() >= l["receipt"]["authority_revision"].as_u64(),
                    "native_profile_receipt_floor",
                )?;
            }
            if let Some(old) = &history.observation {
                reconcile(old, o)?;
            }
            if let Some(old) = &history.seal {
                require(seal.as_ref() == Some(old), "native_profile_seal_changed")?;
                wire::observation(o, Some(old))?;
            }
            if let Some(s) = &seal {
                if let Some(old) = &history.observation {
                    // Check terminal/seal consistency in the reverse import order too.
                    if terminal(old) {
                        for k in [
                            "caller",
                            "reservation_ref",
                            "admission_ref",
                            "native_session_id",
                            "native_task_id",
                            "execution_id",
                            "terminal_cause",
                        ] {
                            require(old[k] == s[k], "native_profile_terminal_seal_conflict")?;
                        }
                        require(
                            old["local_termination"] != "observed_no_execution",
                            "native_profile_terminal_seal_conflict",
                        )?;
                    }
                }
                // Even receipt/observation proofs that rely on a seal validate raw
                // ownership and runtime-verified transcript integrity via result-read.
                result_bytes = Some(assemble(profile, &read_selector, s)?);
            }
        } else {
            wire::lookup(reservation, None)?;
        }
        if selector["kind"] == "result" {
            require(seal.is_some(), "native_profile_result_unavailable")?;
        }
        profile.check()?;

        let kind = selector["kind"].as_str().unwrap();
        let receipt_lookup = requests
            .iter()
            .position(|r| *r == request)
            .map(|i| &lookups[i].1);
        let receipt = if kind == "receipt" {
            receipt_lookup.unwrap()["receipt"].clone()
        } else {
            Value::Null
        };
        let request_ref = if kind == "receipt" {
            json!({"id":request["request_id"],"sha256":codec::structured_hash(request["operation"].as_str().unwrap(), request)?})
        } else {
            Value::Null
        };
        let result_artifact_ref = seal
            .as_ref()
            .map(|s| json!({"id":s["result"]["id"],"sha256":s["result"]["sha256"]}))
            .unwrap_or(Value::Null);
        let retained_observation = if kind == "receipt" {
            receipt_lookup.unwrap()["current"].clone()
        } else {
            json!(observation)
        };
        let record = json!({"kind":kind,"origin":profile.origin(),"profile_ref":profile.profile_ref,
            "store_binding_ref":profile.data.store_binding_ref,"source_manifest_ref":profile.source_ref(),
            "selector":selector,"request_ref":request_ref,"receipt":receipt,"observation":retained_observation,
            "seal":if kind == "result" { json!(seal) } else { Value::Null },
            "result_artifact_ref":if kind == "result" { result_artifact_ref.clone() } else { Value::Null },
            "verified_at_unix_ms":verified_at_unix_ms});
        let mut key = json!({"kind":kind,"origin":profile.origin(),"profile_ref":profile.profile_ref,
            "store_binding_ref":profile.data.store_binding_ref,"source_manifest_ref":profile.source_ref(),"selector":selector});
        match kind {
            "receipt" => {
                key["request_ref"] = request_ref;
                key["receipt"] = receipt;
            }
            "observation" => {
                key["observation_facts"] = facts(observation.as_ref().unwrap());
            }
            "result" => {
                key["seal"] = json!(seal);
                key["result_artifact_ref"] = result_artifact_ref;
                key["terminal_binding"] = terminal_binding(observation.as_ref().unwrap());
            }
            _ => unreachable!(),
        }
        let proof_key_ref = reference("proof-key", &key)?;
        // Commit retained floors only after every read, check, and hash succeeds.
        for (key, l) in lookups {
            history.receipts.insert(key, l["receipt"].clone());
        }
        if kind != "receipt" {
            history.observation = observation;
            history.seal = seal;
        }
        Ok(VerifiedNativeEvidence {
            record,
            proof_key_ref,
            result: if kind == "result" { result_bytes } else { None },
        })
    }

    /// Stored metadata/proof keys never authorize replay. Repeat exact selected
    /// reads, then compare the newly verified stable key; audit times may differ.
    pub fn reverify(
        &self,
        profile: &NativeProfile,
        evidence: &VerifiedNativeEvidence,
        at: u64,
    ) -> Result<VerifiedNativeEvidence> {
        require(
            evidence.record["profile_ref"] == profile.profile_ref,
            "native_profile_foreign_evidence",
        )?;
        let selector = ProofSelector::decode(&codec::canonical(&evidence.record["selector"])?)?;
        let fresh = self.verify(profile, selector, at)?;
        require(
            fresh.proof_key_ref == evidence.proof_key_ref,
            "native_profile_proof_changed",
        )?;
        Ok(fresh)
    }
}

fn assemble(profile: &NativeProfile, selected: &Value, seal: &Value) -> Result<Vec<u8>> {
    let total = seal["result"]["bytes"].as_u64().unwrap() as usize;
    let mut result = Vec::with_capacity(total);
    for _ in 0..64 {
        let selector = json!({"contract":RESULT_READ,"caller":selected["caller"],"reservation_ref":selected["reservation_ref"],
            "seal_ref":wire::seal_ref(seal)?,"artifact_ref":{"id":seal["result"]["id"],"sha256":seal["result"]["sha256"]},
            "offset":result.len(),"max_bytes":16384});
        let response = profile.read(ReadOperation::ResultRead, &selector)?;
        fields(
            &response,
            "contract selector outcome total_bytes bytes next_offset complete",
        )?;
        require(
            response["contract"] == RESULT_READ
                && response["outcome"] == "available"
                && response["total_bytes"] == total,
            "native_profile_result_unavailable",
        )?;
        let chunk = response["bytes"]
            .as_array()
            .ok_or(crate::Error("native_profile_chunk"))?;
        let end = result
            .len()
            .checked_add(chunk.len())
            .ok_or(crate::Error("native_profile_chunk"))?;
        require(
            chunk.len() <= 16384
                && end <= total
                && (end > result.len() || end == total)
                && response["next_offset"] == end
                && response["complete"] == (end == total),
            "native_profile_chunk",
        )?;
        for b in chunk {
            result.push(
                b.as_u64()
                    .and_then(|n| u8::try_from(n).ok())
                    .ok_or(crate::Error("native_profile_octet"))?,
            );
        }
        if end == total {
            break;
        }
    }
    require(result.len() == total, "native_profile_result_read_budget")?;
    require(
        codec::bytes_hash(&result) == seal["result"]["sha256"],
        "native_profile_raw_digest",
    )?;
    Ok(result)
}
