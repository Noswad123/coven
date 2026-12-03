use super::{store::History, trust::TrustedCoordinationCaller, types::*, *};
use crate::native_delivery::{WireData, wire::Row};

// A claim occurs twice in its <=256 KiB stage (request and stored record), so
// four accepted claims occupy <512 KiB. Other fields are bounded scalar/ref
// projections, not expanded manifests/checks/vectors. Keep C's 1 MiB ceiling;
// the request/frame ceilings remain 256 KiB and no Row is truncated.
const PROGRESS_LIMIT: usize = MIB;

pub(super) fn project(
    h: &History,
    q: &ProgressQuery,
    caller: &TrustedCoordinationCaller,
    unsettled: Option<&[u64]>,
) -> NativeResult<Progress> {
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
        let mut blockers = vec!["native import and semantic gates are not established".into()];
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
                    let live = caller
                        .host
                        .sources(&pin.role.caller, s.revision, q.now_unix_ms);
                    match live {
                        Ok(live)
                            if serde_json::to_value(check).ok().as_ref()
                                == Some(live.check.data()) =>
                        {
                            if live
                                .resolver
                                .validate(live.resolved, live.check, q.now_unix_ms)
                                .is_err()
                            {
                                source = "mismatch";
                            }
                        }
                        Ok(_) => source = "unestablished",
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
        } else {
            blockers.push("slot not declared".into())
        }
        if pending.is_some() {
            phase = "unknown";
            blockers.push("pending publication; reads do not confirm".into())
        }
        let selection = s.and_then(|s| s.selection.clone());
        let row = Row {
            caller: pin.role.caller.clone(),
            purpose: pin.role.purpose.clone(),
            assignment_revision: s.map(|s| s.revision).unwrap_or(0),
            phase: phase.into(),
            freshness: freshness.into(),
            source_state: source.into(),
            source_manifest_ref: selection.as_ref().map(|s| s.source_manifest_ref.clone()),
            candidate_seal_ref: None,
            result_artifact_ref: None,
            claim: s.and_then(|s| s.claims.last().map(|(_, c)| c.claim.clone())),
            verification_refs: vec![],
            human_decision_refs: vec![],
            blockers,
            next_gate: "ARC-0036 verified import and explicit semantic services".into(),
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
