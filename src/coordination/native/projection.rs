use super::{store::History, trust::TrustedCoordinationCaller, types::*, *};
use crate::native_delivery::{WireData, wire::Row};

// A claim occurs twice in its <=256 KiB stage (request and stored record), so
// four accepted claims occupy <512 KiB. Four closed pilot observations add
// <64 KiB even with JSON-escaped 128-byte IDs. Decision Ref sets add <40 KiB,
// two escaped exclusion reasons <192 KiB, and other bounded projections <64 KiB.
// Other fields are bounded scalar/ref projections, not expanded manifests/checks/vectors. Keep C's 1 MiB ceiling;
// the request/frame ceilings remain 256 KiB and no Row is truncated.
const PROGRESS_LIMIT: usize = MIB;

pub(super) fn project(
    h: &History,
    q: &ProgressQuery,
    caller: &TrustedCoordinationCaller,
    unsettled: Option<&[u64]>,
) -> NativeResult<Progress> {
    project_with_window(h, q, caller, unsettled, None)
}
pub(super) fn project_with_window(
    h: &History,
    q: &ProgressQuery,
    caller: &TrustedCoordinationCaller,
    unsettled: Option<&[u64]>,
    window: Option<&mut MaterialWindow>,
) -> NativeResult<Progress> {
    project_with_access(
        h,
        q,
        super::authority_callbacks::NativeAccess::ordinary(caller),
        unsettled,
        window,
    )
}
pub(super) fn project_with_access(
    h: &History,
    q: &ProgressQuery,
    access: super::authority_callbacks::NativeAccess<'_>,
    unsettled: Option<&[u64]>,
    window: Option<&mut MaterialWindow>,
) -> NativeResult<Progress> {
    let caller = access.caller;
    let mut sources = super::semantics::ReportingSources::with_access(
        &h.state,
        access,
        q.now_unix_ms,
        q.max_age_ms,
        window,
    );
    let b = h
        .state
        .batch
        .as_ref()
        .or_else(|| {
            h.pending
                .as_ref()
                .and_then(|k| h.entries.get(k))
                .and_then(|e| e.stage.request.as_ref())
                .filter(|r| matches!(&r.control,Control::BindBatch(p) if p.batch_ref==q.batch_ref))
                .and_then(|_| caller.batch(&q.batch_ref))
        })
        .ok_or_else(|| Error::new(Reason::AuthorityUnknown))?;
    if b.batch_ref != q.batch_ref {
        return Err(Error::new(Reason::BindingMismatch));
    }
    let mut rows = Vec::new();
    let mut attempts = Vec::new();
    for pin in &b.pins {
        let s = h.state.slots.get(&pin.role.caller);
        let pending =
            h.pending
                .as_ref()
                .and_then(|key| h.entries.get(key))
                .filter(|e| {
                    e.stage
                        .request
                        .as_ref()
                        .and_then(|r| r.control().ok())
                        .is_some_and(|c| c.caller().is_none_or(|c| *c == pin.role.caller))
                })
                .or_else(|| {
                    h.entries.values().find(|e| {
                        unsettled.is_some_and(|u| {
                            u.contains(&e.stage.revision) || u.contains(&(e.stage.revision + 1))
                        }) && e.stage.request.as_ref().is_some_and(|r| {
                            r.control.caller().is_none_or(|c| *c == pin.role.caller)
                        })
                    })
                });
        let mut blockers =
            vec!["native availability alone is not consumption or human acceptance".into()];
        let (mut phase, mut freshness, mut source) = ("pending", "unestablished", "unestablished");
        if let Some(s) = s {
            if s.selection.is_none() {
                blockers.push("selection pending; no dispatchable packet".into())
            }
            if s.unknown.is_some() {
                phase = "unknown";
                blockers.push("explicit reconciliation required; do not retry".into())
            } else if s.usable_reservation() {
                phase = "reserved"
            }
            if s.unknown.is_none()
                && let Some(o) = &s.facts.observation
            {
                phase = match o["state"].as_str() {
                    Some("running") => "running",
                    Some("result_available") => "submitted",
                    Some("failed") => "failed",
                    Some("terminated") => "terminated",
                    Some("start_unknown") => "unknown",
                    _ => phase,
                };
                if !s.observation_covers_receipts(o) {
                    phase = "unknown";
                    blockers.push("explicit observation does not cover receipt floors".into());
                }
            }
            if let Some(check) = &s.check {
                source = match check.currentness {
                    Currentness::Current => "current",
                    Currentness::Missing => "missing",
                    Currentness::Denied => "denied",
                    Currentness::Mismatch => "mismatch",
                    Currentness::Unestablished => "unestablished",
                };
                freshness = if q.now_unix_ms < check.checked_at_unix_ms {
                    "future"
                } else if check.current(q.now_unix_ms, q.max_age_ms.min(h.state.freshness)) {
                    "fresh"
                } else {
                    "stale"
                };
                // Local selected-file callbacks only, never profile/native I/O.
                // A fresh replacement check must not stand in for the original.
                if source == "current" && freshness == "fresh" {
                    let live = sources.select(&pin.role.caller, s.revision);
                    match live {
                        Ok(live)
                            if live.check.data()["caller"] == serde_json::json!(check.caller)
                                && live.check.data()["assignment_revision"]
                                    == check.assignment_revision
                                && live.check.data()["source_manifest_ref"]
                                    == serde_json::json!(check.source_manifest_ref)
                                && live.check.data()["applicability_generation"]
                                    == serde_json::json!(check.applicability_generation)
                                && live.check.data()["applicability_refs"]
                                    == serde_json::json!(check.applicability_refs)
                                && live.check.data()["decision_refs"]
                                    == serde_json::json!(check.decision_refs)
                                && *live.resolved.manifest_ref() == check.source_manifest_ref =>
                        {
                            let valid = access.validate_sources(&live, q.now_unix_ms).is_ok();
                            sources.row_validated(&pin.role.caller, s.revision, valid);
                            if !valid {
                                source = "mismatch";
                            }
                        }
                        Ok(_) => {
                            sources.row_validated(&pin.role.caller, s.revision, false);
                            source = "unestablished";
                        }
                        Err(_) => source = "missing",
                    }
                }
                if source != "current" || freshness != "fresh" {
                    if s.unknown.is_none() {
                        phase = "blocked";
                    }
                    blockers.push("source check is negative, future or stale".into())
                }
            }
            if let Some(o) = &s.facts.observation {
                let observed = o["observed_at_unix_ms"].as_u64().unwrap();
                if observed > q.now_unix_ms {
                    freshness = "future";
                } else if q.now_unix_ms - observed > q.max_age_ms.min(h.state.freshness) {
                    freshness = "stale";
                }
            }
        } else {
            blockers.push("slot not declared".into())
        }
        if pending.is_some() {
            phase = "unknown";
            blockers.push("pending publication; reads do not confirm".into())
        }
        if pending.is_none()
            && let Some(exclusion) = h
                .state
                .exclusions
                .iter()
                .find(|e| e.assignment_id == pin.role.caller.assignment_id)
        {
            phase = "excluded";
            blockers.push("explicit run-owner exclusion".into());
            blockers.push(exclusion.reason.clone());
        }
        let selection = s.and_then(|s| s.selection.clone());
        let (verification_refs, human_decision_refs, decision_blockers) =
            super::semantics::reporting_decisions(
                &h.state,
                &pin.role.caller,
                q.now_unix_ms,
                q.max_age_ms,
                &mut sources,
            );
        blockers.extend(decision_blockers);
        let row = Row {
            caller: pin.role.caller.clone(),
            purpose: pin.role.purpose.clone(),
            assignment_revision: s.map(|s| s.revision).unwrap_or(0),
            phase: phase.into(),
            freshness: freshness.into(),
            source_state: source.into(),
            source_manifest_ref: selection.as_ref().map(|s| s.source_manifest_ref.clone()),
            candidate_seal_ref: s.and_then(|s| s.facts.seal.as_ref())
                .and_then(|seal| crate::coordination::wire::seal_ref(seal).ok())
                .and_then(|r| serde_json::from_value(r).ok()),
            result_artifact_ref: s.and_then(|s| s.facts.seal.as_ref())
                .and_then(|seal| serde_json::from_value(serde_json::json!({"id":seal["result"]["id"],"sha256":seal["result"]["sha256"]})).ok()),
            claim: s.and_then(|s| s.claims.last().map(|(_, c)| c.claim.clone())),
            verification_refs,
            human_decision_refs,
            blockers,
            next_gate: if pending.is_none() && unsettled.is_some_and(|u|u.is_empty()) && h.state.candidate.as_ref().is_some_and(|c|c.caller==pin.role.caller && super::semantics::reporting_acceptance_at_age(&h.state,c,q.now_unix_ms,q.max_age_ms,&mut sources)) {
                "current explicit human acceptance; not native qualification".into()
            } else { "explicit current source-bound review; no dispatch permission".into() },
        };
        row.validate()
            .map_err(|_| Error::new(Reason::AuthorityCorrupt))?;
        let reference = |value: Option<&serde_json::Value>, outcome: &str| {
            value
                .filter(|v| v["outcome"] == outcome)
                .and_then(|r| crate::coordination::wire::receipt_ref(r).ok())
                .and_then(|r| serde_json::from_value(r).ok())
        };
        attempts.push(AttemptView {
            caller: pin.role.caller.clone(),
            assignment_revision: row.assignment_revision,
            selection,
            reservation_ref: reference(s.and_then(|s| s.facts.reservation.as_ref()), "reserved"),
            admission_ref: reference(s.and_then(|s| s.facts.admission.as_ref()), "admitted"),
            cancellation_ref: reference(
                s.and_then(|s| s.facts.cancellation.as_ref()),
                "cancel_acknowledged",
            ),
            seal_ref: s
                .and_then(|s| s.facts.seal.as_ref())
                .and_then(|s| crate::coordination::wire::seal_ref(s).ok())
                .and_then(|s| serde_json::from_value(s).ok()),
            observation: s.and_then(|s| s.facts.observation.clone()),
            profile_ref: s
                .map(|s| s.declaration.profile_ref.clone())
                .unwrap_or_else(|| pin.profile_ref.clone()),
            origin: s.map(|s| s.facts.origin).unwrap_or(Origin::Unestablished),
            publication: if pending.is_some() {
                Publication::Pending
            } else if s.is_some() {
                Publication::Confirmed
            } else {
                Publication::Absent
            },
        });
        rows.push(row);
    }
    let view = Progress {
        contract: CONTRACT.into(),
        authority_id: caller.authority.clone(),
        workspace_binding: caller.workspace.clone(),
        revision: h.frames as u64,
        batch_ref: b.batch_ref.clone(),
        authorized_batch_vector_ref: b.batch.authorized_batch_vector_ref.clone(),
        composition_vector_ref: h
            .state
            .consumed_vector
            .as_ref()
            .map(|v| {
                let reference = h
                    .state
                    .slot(&v.composer_caller)
                    .ok()
                    .and_then(|s| s.selection.as_ref())
                    .and_then(|s| s.composition_vector_ref.clone())
                    .ok_or_else(|| Error::new(Reason::AuthorityCorrupt))?;
                if c_hash(
                    crate::native_delivery::ReportingDomain::CompositionVector,
                    v,
                )
                .map_err(|_| Error::new(Reason::AuthorityCorrupt))?
                    != reference.sha256
                {
                    return Err(Error::new(Reason::AuthorityCorrupt));
                }
                Ok(reference)
            })
            .transpose()?,
        rows,
        attempts,
        blockers: if unsettled.is_none() {
            vec![
                "durable accounting is unestablished; mutations blocked".into(),
                "read-only diagnostics are not execution permission or native qualification".into(),
            ]
        } else {
            vec![
                "read-only diagnostics are not execution permission or native qualification".into(),
            ]
        },
        read_only: true,
        dispatch_authorized: false,
        native_run_qualified: false,
    };
    if encode(&view)
        .map_err(|_| Error::new(Reason::AuthorityCorrupt))?
        .len()
        > PROGRESS_LIMIT
    {
        return Err(Error::new(Reason::StorageLimit));
    }
    Ok(view)
}
