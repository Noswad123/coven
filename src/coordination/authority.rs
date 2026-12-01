use super::{
    codec::*,
    model::{self, LOCAL, State},
};
use crate::{
    Result,
    error::require,
    ledger, read_fs,
    storage::{self, Delivery, WorkspaceGuard},
    task_mutation::TaskOutput,
};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    time::Duration,
};

const DIRECTORY: &str = "state/coordination-v1";
const MAX_FRAMES: usize = 128;
const MAX_HISTORY: usize = 16 * MAX_BYTES;
const WAIT: Duration = Duration::from_secs(3);

/// Inject this capability from the cooperative control plane, never a worker
/// result or a deserialized actor field. It is not same-UID authentication.
pub trait TrustedLocalCaller {
    fn identity(&self) -> &str;
    fn authorize(&self, request: &Value) -> Result<()>;
}
/// Explicit operator invocation is the CLI trust boundary. This does not resolve
/// native execution consent and cannot authorize a provider or native dispatch.
pub struct LocalOperator {
    identity: String,
}
impl LocalOperator {
    pub fn new(identity: &str) -> Result<Self> {
        id(&json!(identity))?;
        Ok(Self {
            identity: identity.into(),
        })
    }
}
impl TrustedLocalCaller for LocalOperator {
    fn identity(&self) -> &str {
        &self.identity
    }
    fn authorize(&self, _: &Value) -> Result<()> {
        Ok(())
    }
}

struct History {
    state: State,
    frames: Vec<(PathBuf, Vec<u8>)>,
    keys: BTreeMap<String, (Value, Value)>,
    previous: Value,
    bytes: usize,
}
fn frame_path(revision: usize) -> PathBuf {
    Path::new(DIRECTORY).join(format!("{revision:06}.json"))
}
fn current_binding(root: &Path, expected: &Value) -> Result<()> {
    let view =
        selected_ledger(root)?.ok_or(crate::Error("coordination_existing_ledger_required"))?;
    require(
        expected == &json!({"workspace_id":view.workspace_id(),"epoch_id":view.epoch_id()}),
        "coordination_authority_binding_changed",
    )
}

// Only errors while reading already-selected stored authority cross this seam.
// Caller/request codec and schema failures must retain their invalid classification.
fn selected_ledger(root: &Path) -> Result<Option<ledger::View>> {
    ledger::read(root)
        .map_err(|_| crate::Error("coordination_selected_ledger_unavailable_or_corrupt"))
}

fn checked_history(root: &Path) -> Result<History> {
    load(root).map_err(|error| match error.code() {
        "coordination_authority_binding_changed"
        | "coordination_existing_ledger_required"
        | "coordination_selected_ledger_unavailable_or_corrupt"
        | "input_or_storage_unavailable" => error,
        _ => crate::Error("coordination_authority_corrupt_or_unsupported"),
    })
}
fn outcome(request: &Value, revision: usize, reason: Option<&str>) -> Result<Value> {
    Ok(
        json!({"contract":LOCAL,"authority_id":request["authority_id"],"request_id":request["request_id"],"request_sha256":structured_hash("coordination",request)?,"revision":revision,"outcome":if reason.is_some(){"rejected"}else{"recorded"},"reason":reason}),
    )
}
fn load(root: &Path) -> Result<History> {
    let directory = read_fs::managed(root, Path::new(DIRECTORY), true)?;
    let mut entries = Vec::new();
    match std::fs::read_dir(directory) {
        Ok(iter) => {
            for (index, entry) in iter.enumerate() {
                require(index < MAX_FRAMES + 16, "coordination_history_limit")?;
                let entry = entry?;
                let name = entry
                    .file_name()
                    .into_string()
                    .map_err(|_| crate::Error("coordination_history_name"))?;
                // Inert failed-publication temporary files never become authority.
                if name.starts_with(".handoff-") && name.ends_with(".tmp") {
                    continue;
                }
                entries.push(name);
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    entries.sort();
    require(entries.len() <= MAX_FRAMES, "coordination_history_limit")?;
    let mut h = History {
        state: State::default(),
        frames: Vec::new(),
        keys: BTreeMap::new(),
        previous: Value::Null,
        bytes: 0,
    };
    for (index, name) in entries.iter().enumerate() {
        let revision = index + 1;
        let relative = frame_path(revision);
        require(
            relative.file_name().unwrap() == name.as_str(),
            "coordination_history_gap_or_foreign_file",
        )?;
        let path = read_fs::managed(root, &relative, false)?;
        let raw = read_fs::read_regular(&path, MAX_BYTES)?;
        h.bytes += raw.len();
        require(h.bytes <= MAX_HISTORY, "coordination_history_bytes")?;
        let frame = decode(&raw)?;
        fields(&frame, "payload sha256")?;
        digest(&frame["sha256"])?;
        let p = &frame["payload"];
        fields(p, "contract revision previous request operator outcome")?;
        require(
            p["contract"] == LOCAL
                && p["revision"] == revision
                && p["previous"] == h.previous
                && frame["sha256"] == structured_hash("coordination", p)?,
            "coordination_corrupt_history",
        )?;
        let req = &p["request"];
        model::schema(req)?;
        id(&p["operator"])?;
        require(
            req["expected_revision"] == index && !h.keys.contains_key(id(&req["request_id"])?),
            "coordination_corrupt_request_binding",
        )?;
        if index == 0 {
            require(
                req["operation"] == "initialize",
                "coordination_initialization_missing",
            )?;
        }
        let mut next = h.state.clone();
        let error = next.reduce(req, text(&p["operator"])?).err();
        let expected = outcome(req, revision, error.as_ref().map(|e| e.code()))?;
        require(
            p["outcome"] == expected && (index != 0 || error.is_none()),
            "coordination_corrupt_transition",
        )?;
        if error.is_none() {
            h.state = next;
        }
        h.keys
            .insert(id(&req["request_id"])?.into(), (req.clone(), expected));
        h.previous = frame["sha256"].clone();
        h.frames.push((relative, raw));
    }
    if !h.frames.is_empty() {
        current_binding(root, &h.state.binding)?;
    }
    Ok(h)
}

#[must_use]
pub struct MutationReport {
    pub receipt: Value,
    pub delivery: Delivery,
}

/// One controlled local mutation. Invalid schema/authorization has no effects.
/// Same key/same canonical request confirms retained history; a read never does.
pub fn apply(root: &Path, raw: &[u8], caller: &impl TrustedLocalCaller) -> Result<MutationReport> {
    apply_with(root, raw, caller, &storage::SystemEvidenceIo)
}
fn apply_with(
    root: &Path,
    raw: &[u8],
    caller: &impl TrustedLocalCaller,
    io: &impl storage::EvidenceIo,
) -> Result<MutationReport> {
    let request = decode(raw)?;
    model::schema(&request)?;
    caller.authorize(&request)?;
    id(&json!(caller.identity()))?;
    let root = read_fs::workspace(root)?;
    // Require an explicit extant ledger even before acquiring a mutation lock.
    require(
        selected_ledger(&root)?.is_some(),
        "coordination_existing_ledger_required",
    )?;
    let guard = WorkspaceGuard::acquire(&root, WAIT)?;
    let h = checked_history(&root)?;
    if let Some((bound, receipt)) = h.keys.get(id(&request["request_id"])?) {
        require(bound == &request, "coordination_request_binding_conflict")?;
        // Confirm the entire retained prefix, not only the last frame.
        let mut delivery = Delivery::Committed;
        for (path, bytes) in &h.frames {
            if storage::confirm_existing_with(&guard, path, bytes, io)?
                == Delivery::DurabilityUncertain
            {
                delivery = Delivery::DurabilityUncertain;
            }
        }
        return Ok(MutationReport {
            receipt: receipt.clone(),
            delivery,
        });
    }
    require(
        request["expected_revision"] == h.frames.len(),
        "coordination_revision_conflict",
    )?;
    require(h.frames.len() < MAX_FRAMES, "coordination_history_limit")?;
    if h.frames.is_empty() {
        require(
            request["operation"] == "initialize",
            "coordination_initialization_missing",
        )?;
        current_binding(&root, &request["payload"])?;
    } else {
        require(
            request["authority_id"] == h.state.authority,
            "coordination_foreign_authority",
        )?;
    }
    let mut next = h.state.clone();
    let error = next.reduce(&request, caller.identity()).err();
    let receipt = outcome(
        &request,
        h.frames.len() + 1,
        error.as_ref().map(|e| e.code()),
    )?;
    let payload = json!({"contract":LOCAL,"revision":h.frames.len()+1,"previous":h.previous,"request":request,"operator":caller.identity(),"outcome":receipt});
    let frame = json!({"sha256":structured_hash("coordination",&payload)?,"payload":payload});
    let encoded = canonical(&frame)?;
    require(
        encoded.len() <= MAX_BYTES && h.bytes + encoded.len() <= MAX_HISTORY,
        "coordination_history_bytes",
    )?;
    storage::prepare_directory_with(&guard, Path::new(DIRECTORY), io)?;
    // A prior uncertain frame must be explicitly confirmed before a successor.
    for (path, bytes) in &h.frames {
        if storage::confirm_existing_with(&guard, path, bytes, io)? == Delivery::DurabilityUncertain
        {
            return Err(crate::Error("coordination_prior_durability_unknown"));
        }
    }
    let delivery =
        storage::publish_new_with(&guard, &frame_path(h.frames.len() + 1), &encoded, io)?;
    Ok(MutationReport { receipt, delivery })
}

/// Original immutable local decision, separate from any current progress view.
pub fn lookup(root: &Path, raw: &[u8]) -> Result<Value> {
    let q = decode(raw)?;
    fields(&q, "contract authority_id request_id")?;
    require(q["contract"] == LOCAL, "coordination_local_version")?;
    id(&q["authority_id"])?;
    id(&q["request_id"])?;
    let root = read_fs::workspace(root)?;
    let _guard = WorkspaceGuard::existing(&root, WAIT)?;
    let h = checked_history(&root)?;
    require(
        !h.frames.is_empty() && q["authority_id"] == h.state.authority,
        "coordination_authority_unknown",
    )?;
    Ok(
        json!({"contract":LOCAL,"outcome":if h.keys.contains_key(id(&q["request_id"])?) {"found"}else{"not_found"},"receipt":h.keys.get(id(&q["request_id"])?).map(|(_,r)|r)}),
    )
}

/// Pure derived view. Planning observations are supplied by the caller, never
/// read from or written back to planning Markdown. Missing authority is unknown.
pub fn progress(root: &Path, raw: &[u8]) -> Result<Value> {
    progress_impl(root, raw, None)
}

/// The same pure projection under an already-held matching workspace guard.
/// Allows a controller to publish a derived snapshot without recursively locking.
/// Does not grant mutation, native dispatch or reporting delivery authority.
pub fn progress_with_guard(root: &Path, raw: &[u8], guard: &WorkspaceGuard) -> Result<Value> {
    progress_impl(root, raw, Some(guard))
}

fn progress_impl(root: &Path, raw: &[u8], guard: Option<&WorkspaceGuard>) -> Result<Value> {
    let q = decode(raw)?;
    fields(&q, "contract authority_id now_unix_ms max_age_ms planning")?;
    require(q["contract"] == LOCAL, "coordination_local_version")?;
    id(&q["authority_id"])?;
    let now = uint(&q["now_unix_ms"])?;
    let max_age = uint(&q["max_age_ms"])?;
    let planning = list(&q["planning"])?;
    for p in planning {
        fields(p, "ticket_ref status")?;
        exact_ref(&p["ticket_ref"])?;
        require(
            !text(&p["status"])?.is_empty(),
            "coordination_planning_status",
        )?;
    }
    require(
        planning
            .windows(2)
            .all(|w| w[0]["ticket_ref"]["id"].as_str() < w[1]["ticket_ref"]["id"].as_str()),
        "coordination_planning_order",
    )?;
    let root = read_fs::workspace(root)?;
    let _owned_guard = match guard {
        Some(guard) => {
            guard.validate_for(&root)?;
            None
        }
        None => Some(WorkspaceGuard::existing(&root, WAIT)?),
    };
    let h = checked_history(&root)?;
    require(
        !h.frames.is_empty() && q["authority_id"] == h.state.authority,
        "coordination_authority_unknown",
    )?;
    let runs: Vec<_> = h.state.runs.values().map(|r| {
        let (eligible, blockers) = h.state.composition_with_age(r, now, max_age);
        json!({"run":r.declaration,"structural_composition_eligible":eligible,"blockers":blockers,"exclusions":r.exclusions,"unchanged_parent_criteria_satisfied":r.exclusions.is_empty() && eligible,"consumption":r.consumed,"native_qualified":false,"dispatch_eligible":false,"next_gate":"ARC-0021 native adapter and explicit qualification"})
    }).collect();
    let assignments: Vec<_> = h.state.assignments.iter().map(|(key,a)| {
        let attempt = a.attempt();
        let observation = attempt.and_then(|a| a.observation.as_ref());
        let observed_at = observation.and_then(|o| o["observed_at_unix_ms"].as_u64());
        let run_max_age = h.state.runs[a.declaration["run_id"].as_str().unwrap()].declaration["freshness_ms"].as_u64().unwrap();
        let fresh = observed_at.is_some_and(|t| t <= now && now - t <= max_age.min(run_max_age));
        let candidate = h.state.candidate_with_age(key, now, max_age);
        let stale_inputs = attempt.is_some_and(|at| at.revision != a.revision);
        let observation_causal = attempt.zip(observation).map(|(at,o)| at.observation_covers_receipts(o));
        let unknown = attempt.is_some_and(|at| at.unknown.is_some()) || observation_causal == Some(false);
        let phase = if unknown {"unknown"} else if stale_inputs {"stale_inputs"} else if !fresh && observation.is_some() {"stale_evidence"} else if candidate.is_some() {"review_blocked"} else if let Some(o) = observation {o["state"].as_str().unwrap_or("unknown")} else if attempt.and_then(|at|at.admission.as_ref()).is_some_and(|p|p["receipt"]["outcome"] == "admitted") {"admitted"} else if attempt.and_then(|at|at.reservation.as_ref()).is_some_and(|p|p["receipt"]["outcome"] == "reserved") {"reserved"} else if attempt.is_some() {"awaiting_reservation"} else {"planned"};
        let applicable = |d: &&Value| d["payload"]["assignment_revision"] == a.revision && candidate.as_ref() == Some(&d["payload"]["result_ref"]) && a.decision_applicable(d,now,max_age.min(run_max_age));
        let current_decisions: Vec<_> = a.decisions.iter().filter(applicable).collect();
        let historical_decisions: Vec<_> = a.decisions.iter().filter(|d| !applicable(d)).collect();
        let last_verified = current_decisions.iter().rev().find(|d| d["operation"] == "verify").map(|d| &d["payload"]["evidence_ref"]);
        json!({
            "assignment_id":key, "assignment_revision":a.revision, "declaration":a.declaration,
            "planned_ticket_status":planning.iter().find(|p|p["ticket_ref"] == a.declaration["ticket_ref"]).map(|p|&p["status"]),
            "operational_phase":phase, "owner":a.declaration["owner"], "candidate":candidate,
            "freshness":if observed_at.is_none(){"unknown"}else if fresh{"fresh_persisted_only"}else{"stale"},
            "last_observed_at_unix_ms":observed_at, "last_verified_event":last_verified,
            "decisions":current_decisions, "historical_decisions":historical_decisions, "attempt_id":a.current,
            "previous_attempt_id":attempt.map(|at|&at.previous), "observation":observation, "observation_causal":observation_causal,
            "reservation_ref":attempt.and_then(|at|at.reservation.as_ref()).filter(|p|p["receipt"]["outcome"] == "reserved").and_then(|p|super::wire::receipt_ref(&p["receipt"]).ok()),
            "admission_ref":attempt.and_then(|at|at.admission.as_ref()).filter(|p|p["receipt"]["outcome"] == "admitted").and_then(|p|super::wire::receipt_ref(&p["receipt"]).ok()),
            "cancellation_ref":attempt.and_then(|at|at.cancellation.as_ref()).filter(|p|p["receipt"]["outcome"] == "cancel_acknowledged").and_then(|p|super::wire::receipt_ref(&p["receipt"]).ok()),
            "capsule_operations":attempt.map(|at|json!({"reserve":capsule_key(at.reservation.as_ref()),"admit":capsule_key(at.admission.as_ref()),"cancel":capsule_key(at.cancellation.as_ref())})),
            "sealed_result_ref":attempt.and_then(|at|at.seal.as_ref()).and_then(|s|super::wire::seal_ref(s).ok()),
            "worker_claim":attempt.and_then(|at|at.claim.as_ref()).map(|p|json!({"evidence_class":"worker_claim","claim":p})),
            "unknown_reason":attempt.and_then(|at|at.unknown.as_ref()), "evidence_class":"fixture",
            "native_qualified":false, "dispatch_eligible":false, "accepted_native_result":false,
            "blocker":if unknown{"reconcile original operation; do not rerun"}else if stale_inputs{"changed inputs require linked rework"}else if !fresh{"no fresh persisted observation"}else{"fixture evidence cannot qualify native execution"},
            "next_gate":"explicit local review; ARC-0021 native qualification remains separate"
        })
    }).collect();
    let view = json!({"contract":LOCAL,"authority_id":h.state.authority,"binding":h.state.binding,"revision":h.frames.len(),"runs":runs,"assignments":assignments,"native_qualified":false,"dispatch_eligible":false,"read_only":true});
    require(
        canonical(&view)?.len() <= MAX_BYTES,
        "coordination_view_size_limit",
    )?;
    Ok(view)
}

fn capsule_key(pair: Option<&Value>) -> Option<Value> {
    pair.map(|p|json!({"caller":p["request"]["caller"],"operation":p["request"]["operation"],"request_id":p["request"]["request_id"],"request_sha256":p["receipt"]["request_sha256"],"receipt_ref":super::wire::receipt_ref(&p["receipt"]).ok(),"outcome":p["receipt"]["outcome"],"evidence_class":"fixture"}))
}

/// Thin CLI boundary: fixed bounded JSON and truthful exit classes.
pub fn command(
    operation: &str,
    root: &Path,
    file: &Path,
    operator: Option<&str>,
    trust_local_operator: bool,
) -> TaskOutput {
    let result = (|| -> Result<(Value, u8)> {
        let raw = read_fs::read_regular(file, MAX_BYTES)?;
        match operation {
            "apply" => {
                require(
                    trust_local_operator,
                    "coordination_explicit_operator_required",
                )?;
                let caller = LocalOperator::new(
                    operator.ok_or(crate::Error("coordination_operator_required"))?,
                )?;
                let report = apply(root, &raw, &caller)?;
                let uncertain = report.delivery == Delivery::DurabilityUncertain;
                let code = if uncertain {
                    2
                } else if report.receipt["outcome"] == "rejected" {
                    1
                } else {
                    0
                };
                Ok((
                    json!({"contract":LOCAL,"receipt":report.receipt,"delivery":if uncertain{"durability_unconfirmed"}else{"committed"}}),
                    code,
                ))
            }
            "lookup" => {
                let v = lookup(root, &raw)?;
                let code = if v["outcome"] == "found" { 0 } else { 2 };
                Ok((v, code))
            }
            "progress" => Ok((progress(root, &raw)?, 0)),
            _ => Err(crate::Error("coordination_local_operation")),
        }
    })();
    let (value, exit_code) = match result {
        Ok(v) => v,
        Err(e) => {
            let unknown = matches!(
                e.code(),
                "input_or_storage_unavailable"
                    | "workspace_lock_busy"
                    | "coordination_authority_unknown"
                    | "coordination_prior_durability_unknown"
                    | "coordination_existing_ledger_required"
                    | "coordination_authority_binding_changed"
                    | "coordination_selected_ledger_unavailable_or_corrupt"
            ) || e.code() == "coordination_authority_corrupt_or_unsupported"
                || e.code() == "coordination_view_size_limit"
                || e.code().starts_with("coordination_corrupt")
                || e.code().starts_with("coordination_history");
            (
                json!({"contract":LOCAL,"outcome":if unknown{"unknown"}else{"invalid_or_conflict"},"reason":e.code(),"native_qualified":false,"dispatch_eligible":false}),
                if unknown { 2 } else { 1 },
            )
        }
    };
    TaskOutput {
        stdout: format!("{}\n", value),
        warnings: Vec::new(),
        exit_code,
    }
}

#[cfg(test)]
pub(super) fn apply_test_io(
    root: &Path,
    raw: &[u8],
    caller: &impl TrustedLocalCaller,
    io: &impl storage::EvidenceIo,
) -> Result<MutationReport> {
    apply_with(root, raw, caller, io)
}
