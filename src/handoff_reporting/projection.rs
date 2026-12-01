use super::*;
use crate::coordination::codec;
use std::collections::BTreeMap;

pub(super) const ASSIGNMENT_FIELDS: &str = "declaration assignment_revision attempt_id previous_attempt_id operational_phase candidate freshness observation_causal reservation_ref admission_ref cancellation_ref sealed_result_ref capsule_operations unknown_reason blocker next_gate worker_claim decisions historical_decision_refs observation evidence_class";

pub(super) fn progress(
    root: &Path,
    guard: &WorkspaceGuard,
    batch: &Batch,
    now: u64,
) -> Result<Value> {
    let query = json!({"contract":"coven.coordination.v1","authority_id":batch.coordination_authority_id,"now_unix_ms":now,"max_age_ms":60000,"planning":[]});
    let progress =
        crate::coordination::progress_with_guard(root, &codec::canonical(&query)?, guard)?;
    require(
        progress["binding"] == serde_json::to_value(&batch.workspace_binding)?,
        "reporting_workspace_binding_changed",
    )?;
    Ok(progress)
}
pub(super) fn binding<'a>(
    selection: &Selection,
    progress: &'a Value,
) -> (Binding, Option<&'a Value>) {
    let row = progress["assignments"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| {
            a["assignment_id"] == selection.caller.assignment_id
                && a["declaration"]["run_id"] == selection.caller.run_id
        });
    let Some(row) = row else {
        return (Binding::Missing, None);
    };
    let matching = row["assignment_revision"] == selection.assignment_revision
        && row["attempt_id"] == selection.caller.attempt_id
        && [
            ("ticket_ref", &selection.ticket_ref),
            ("scope_ref", &selection.scope_ref),
            ("context_ref", &selection.context_ref),
            ("inputs_ref", &selection.inputs_ref),
        ]
        .iter()
        .all(|(key, r)| serde_json::to_value(r).is_ok_and(|r| row["declaration"][key] == r));
    (
        if matching {
            Binding::Matching
        } else {
            Binding::Drifted
        },
        Some(row),
    )
}
fn material_assignment(row: &Value) -> Value {
    let mut out = serde_json::Map::new();
    for key in ASSIGNMENT_FIELDS.split_whitespace() {
        let value = match key {
            "historical_decision_refs" => json!(
                row["historical_decisions"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|d| d["decision_ref"].clone())
                    .collect::<Vec<_>>()
            ),
            "observation" => {
                let mut o = row[key].clone();
                if let Some(o) = o.as_object_mut() {
                    o.remove("authority_revision");
                    o.remove("observed_at_unix_ms");
                }
                o
            }
            _ => row[key].clone(),
        };
        out.insert(key.into(), value);
    }
    Value::Object(out)
}
pub(super) fn resolve(
    c: &Controller<'_>,
    reference: &ExactRef,
) -> Result<(ArtifactResolution, Option<RetainedArtifact>)> {
    schema::rf(reference)?;
    let (outcome, retained) = match c.artifacts.resolve(reference)? {
        ArtifactOutcome::Resolved(bytes) => {
            require(bytes.len() <= schema::MAX, "reporting_artifact_limit")?;
            if codec::bytes_hash(&bytes) == reference.sha256 {
                (
                    ResolutionOutcome::Resolved,
                    Some(RetainedArtifact {
                        reference: reference.clone(),
                        bytes,
                    }),
                )
            } else {
                (ResolutionOutcome::Mismatch, None)
            }
        }
        ArtifactOutcome::Missing => (ResolutionOutcome::Missing, None),
        ArtifactOutcome::Denied => (ResolutionOutcome::Denied, None),
        ArtifactOutcome::Mismatch => (ResolutionOutcome::Mismatch, None),
    };
    Ok((
        ArtifactResolution {
            reference: reference.clone(),
            outcome,
        },
        retained,
    ))
}
fn source(c: &Controller<'_>, selection: &Selection) -> Result<SourceResolution> {
    let fact = c.sources.currentness(selection)?;
    require(
        fact.source_manifest_ref == selection.source_manifest_ref,
        "reporting_source_binding",
    )?;
    Ok(fact)
}
type ResolvedPublication = (
    Vec<ArtifactResolution>,
    SourceResolution,
    Vec<RetainedArtifact>,
);
pub(super) fn resolve_publication(
    c: &Controller<'_>,
    selection: &Selection,
    p: &Publication,
) -> Result<ResolvedPublication> {
    let mut refs = p.evidence_refs.clone();
    for check in &p.body.reported_checks {
        refs.extend(check.evidence_refs.clone());
    }
    refs.sort();
    refs.dedup();
    require(refs.len() <= 256, "reporting_refs_limit")?;
    let mut facts = Vec::new();
    let mut artifacts = Vec::new();
    for r in refs {
        let (fact, artifact) = resolve(c, &r)?;
        facts.push(fact);
        if let Some(a) = artifact {
            artifacts.push(a);
            require(
                artifacts.iter().map(|a| a.bytes.len()).sum::<usize>() <= schema::MAX,
                "reporting_artifact_limit",
            )?;
        }
    }
    Ok((facts, source(c, selection)?, artifacts))
}
pub(super) fn derive(
    c: &Controller<'_>,
    root: &Path,
    guard: &WorkspaceGuard,
    h: &store::History,
    reference: &ExactRef,
    now: u64,
) -> Result<Preview> {
    let batch = h.batch(reference)?;
    let progress = progress(root, guard, batch, now)?;
    let run = progress["runs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["run"]["run_id"] == batch.run_id)
        .cloned();
    let mut rows = Vec::new();
    let mut artifacts = BTreeMap::new();
    for selection in &batch.selections {
        let (binding, assignment) = binding(selection, &progress);
        let head = h.head(reference, &selection.caller);
        let (evidence, source, resolved) = if let Some((_, p)) = &head {
            resolve_publication(c, selection, p)?
        } else {
            (Vec::new(), source(c, selection)?, Vec::new())
        };
        for a in resolved {
            if let Some(prior) = artifacts.insert(a.reference.clone(), a.bytes.clone()) {
                require(prior == a.bytes, "reporting_external_drift")?;
            }
            require(
                artifacts.len() <= 256
                    && artifacts.values().map(Vec::len).sum::<usize>() <= schema::MAX,
                "reporting_artifact_limit",
            )?;
        }
        rows.push(SelectedRow {
            selection: selection.clone(),
            binding,
            assignment: assignment.map(material_assignment),
            publication_ref: head.as_ref().map(|(r, _)| r.clone()),
            publication: head.map(|(_, p)| p.clone()),
            evidence,
            source,
        });
    }
    let basis = Basis {
        batch_ref: reference.clone(),
        summary_policy: batch.summary_policy.clone(),
        run,
        rows,
    };
    let basis_sha256 = schema::hash("basis", &basis)?;
    let logical_summary_key = schema::hash(
        "summary-key",
        &json!({"batch_ref":reference,"basis_sha256":basis_sha256,"summary_policy":batch.summary_policy}),
    )?;
    let report = Report {
        contract: CONTRACT.into(),
        batch_ref: reference.clone(),
        basis_sha256: basis_sha256.clone(),
        logical_summary_key: logical_summary_key.clone(),
        summary_utf8: render(&basis)?,
        basis,
        native_qualified: false,
        automatic_delivery_supported: false,
    };
    let preview = Preview {
        contract: CONTRACT.into(),
        batch_ref: reference.clone(),
        basis_sha256,
        logical_summary_key,
        report,
        artifacts: artifacts
            .into_iter()
            .map(|(reference, bytes)| RetainedArtifact { reference, bytes })
            .collect(),
    };
    schema::bounded(&preview)?;
    Ok(preview)
}
pub(super) fn render(basis: &Basis) -> Result<String> {
    let text = format!(
        "Review required: selected worker handoffs, including pending/partial/failed siblings.\nWorker claims/checks are unverified; fixture review is not native or ticket acceptance.\nProduction delivery unsupported/manual; no automatic code, retry or acceptance.\nNext gate: explicit controller review of each row's blockers and next_gate.\n{}\n",
        serde_json::to_string_pretty(basis)?
    );
    require(text.len() <= 65536, "reporting_render_limit")?;
    Ok(text)
}
pub(super) fn eligible(report: &Report) -> bool {
    report.basis.run.is_some()
        && report.basis.rows.iter().all(|r| {
            r.binding == Binding::Matching
                && r.source.outcome == SourceOutcome::Current
                && r.evidence
                    .iter()
                    .all(|e| e.outcome == ResolutionOutcome::Resolved)
        })
}
