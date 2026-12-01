use super::{CONTRACT, types::*};
use crate::{Result, coordination::codec, error::require};
use serde::Serialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

pub(super) const MAX: usize = 1_048_576;
pub(super) fn text(v: &Value) -> Result<&str> {
    v.as_str().ok_or(crate::Error("reporting_string"))
}
pub(super) fn fields(v: &Value, names: &str) -> Result<()> {
    let o = v.as_object().ok_or(crate::Error("reporting_object"))?;
    require(
        o.len() == names.split_whitespace().count()
            && names.split_whitespace().all(|k| o.contains_key(k)),
        "reporting_closed_schema",
    )
}
pub(super) fn id(s: &str) -> Result<()> {
    require(
        !s.is_empty() && s.len() <= 128 && s.is_ascii() && !s.bytes().any(|b| b.is_ascii_control()),
        "reporting_id",
    )
}
pub(super) fn digest(s: &str) -> Result<()> {
    require(
        s.len() == 64
            && s.bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
        "reporting_digest",
    )
}
pub(super) fn rf(r: &ExactRef) -> Result<()> {
    id(&r.id)?;
    digest(&r.sha256)
}
pub(super) fn uint(v: &Value) -> Result<u64> {
    v.as_u64()
        .filter(|n| *n <= 9_007_199_254_740_991)
        .ok_or(crate::Error("reporting_uint"))
}
pub(super) fn bounded<T: Serialize>(v: &T) -> Result<Vec<u8>> {
    let raw = codec::canonical(&serde_json::to_value(v)?)?;
    require(raw.len() <= MAX, "reporting_size_limit")?;
    Ok(raw)
}
pub(super) fn hash<T: Serialize>(kind: &str, value: &T) -> Result<String> {
    require(
        matches!(
            kind,
            "batch" | "handoff" | "basis" | "report" | "summary-key" | "delivery-key" | "frame"
        ),
        "reporting_hash_domain",
    )?;
    let mut h = Sha256::new();
    h.update(format!("{CONTRACT}/{kind}\n"));
    h.update(bounded(value)?);
    Ok(format!("{:x}", h.finalize()))
}
pub(super) fn reference<T: Serialize>(kind: &str, value: &T) -> Result<ExactRef> {
    let sha256 = hash(kind, value)?;
    Ok(ExactRef {
        id: sha256.clone(),
        sha256,
    })
}
pub(super) fn refs(refs: &[ExactRef]) -> Result<()> {
    require(refs.len() <= 256, "reporting_refs_limit")?;
    for r in refs {
        rf(r)?;
    }
    require(refs.windows(2).all(|w| w[0] < w[1]), "reporting_refs_order")
}
fn string(s: &str) -> Result<()> {
    require(
        !s.trim().is_empty()
            && s.len() <= 16384
            && !s.chars().any(|c| {
                (c < ' ' && !matches!(c, '\n' | '\r' | '\t')) || ('\u{7f}'..='\u{9f}').contains(&c)
            }),
        "reporting_text_limit",
    )
}
pub(super) fn selection(s: &Selection) -> Result<()> {
    crate::coordination::wire::caller(&serde_json::to_value(&s.caller)?)?;
    require(
        s.assignment_revision > 0 && s.assignment_revision <= 9_007_199_254_740_991,
        "reporting_assignment_revision",
    )?;
    for r in [
        &s.ticket_ref,
        &s.scope_ref,
        &s.context_ref,
        &s.inputs_ref,
        &s.source_manifest_ref,
    ] {
        rf(r)?;
    }
    Ok(())
}
pub(super) fn batch(b: &Batch) -> Result<()> {
    id(&b.batch_id)?;
    id(&b.coordination_authority_id)?;
    id(&b.run_id)?;
    for s in [
        &b.workspace_binding.workspace_id,
        &b.workspace_binding.epoch_id,
    ] {
        require(
            s.len() == 32
                && s.bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
            "reporting_workspace_binding",
        )?;
    }
    require(
        !b.selections.is_empty() && b.selections.len() <= 64,
        "reporting_selections_limit",
    )?;
    require(
        b.summary_policy
            == SummaryPolicy {
                trigger: "each_material_change".into(),
                renderer: "actionable-v1".into(),
                max_report_bytes: 65536,
            },
        "reporting_summary_policy",
    )?;
    for s in &b.selections {
        selection(s)?;
        require(
            s.caller.authority_id == b.coordination_authority_id && s.caller.run_id == b.run_id,
            "reporting_selection_namespace",
        )?;
    }
    require(
        b.selections.windows(2).all(|w| w[0].caller < w[1].caller),
        "reporting_selection_order",
    )
}
pub(super) fn publication(p: &Publication) -> Result<()> {
    rf(&p.batch_ref)?;
    id(&p.publication_id)?;
    crate::coordination::wire::caller(&serde_json::to_value(&p.caller)?)?;
    require(
        p.assignment_revision > 0 && p.assignment_revision <= 9_007_199_254_740_991,
        "reporting_assignment_revision",
    )?;
    rf(&p.source_manifest_ref)?;
    if let Some(r) = &p.supersedes_ref {
        rf(r)?;
    }
    string(&p.body.summary)?;
    string(&p.body.next_gate)?;
    require(
        p.body.reported_checks.len() <= 64 && p.body.blockers.len() <= 64,
        "reporting_body_limit",
    )?;
    for b in &p.body.blockers {
        string(b)?;
    }
    for c in &p.body.reported_checks {
        string(&c.name)?;
        refs(&c.evidence_refs)?;
    }
    require(
        p.body
            .reported_checks
            .windows(2)
            .all(|w| w[0].name < w[1].name),
        "reporting_check_order",
    )?;
    refs(&p.evidence_refs)
}
pub(super) fn request(raw: &[u8]) -> Result<Value> {
    let v = codec::decode(raw)?;
    fields(
        &v,
        "contract authority_id request_id expected_revision at_unix_ms operation payload",
    )?;
    require(v["contract"] == CONTRACT, "reporting_version")?;
    id(text(&v["authority_id"])?)?;
    id(text(&v["request_id"])?)?;
    uint(&v["expected_revision"])?;
    uint(&v["at_unix_ms"])?;
    let p = &v["payload"];
    match text(&v["operation"])? {
        "bind_batch" => batch(&serde_json::from_value(p.clone())?)?,
        "publish_handoff" => publication(&serde_json::from_value(p.clone())?)?,
        "publish_report" => {
            fields(p, "batch_ref expected_basis_sha256")?;
            rf(&serde_json::from_value(p["batch_ref"].clone())?)?;
            digest(text(&p["expected_basis_sha256"])?)?;
        }
        "prepare_delivery" => {
            fields(p, "batch_ref report_ref")?;
            rf(&serde_json::from_value(p["batch_ref"].clone())?)?;
            rf(&serde_json::from_value(p["report_ref"].clone())?)?;
        }
        _ => return Err(crate::Error("reporting_operation")),
    }
    Ok(v)
}
fn selector(raw: &[u8], names: &str) -> Result<Value> {
    let v = codec::decode(raw)?;
    fields(&v, names)?;
    require(v["contract"] == CONTRACT, "reporting_version")?;
    id(text(&v["authority_id"])?)?;
    Ok(v)
}
pub(super) fn batch_selector(raw: &[u8]) -> Result<Value> {
    let v = selector(raw, "contract authority_id batch_ref now_unix_ms")?;
    rf(&serde_json::from_value(v["batch_ref"].clone())?)?;
    uint(&v["now_unix_ms"])?;
    Ok(v)
}
pub(super) fn lookup_selector(raw: &[u8]) -> Result<Value> {
    let v = selector(raw, "contract authority_id request_id")?;
    id(text(&v["request_id"])?)?;
    Ok(v)
}
pub(super) fn intent_selector(raw: &[u8]) -> Result<Value> {
    let v = selector(raw, "contract authority_id intent_ref now_unix_ms")?;
    rf(&serde_json::from_value(v["intent_ref"].clone())?)?;
    uint(&v["now_unix_ms"])?;
    Ok(v)
}
pub(super) fn artifacts(a: &[RetainedArtifact]) -> Result<()> {
    // Each retained occurrence is included in the frame and aggregate byte limits.
    require(a.len() <= 256, "reporting_refs_limit")?;
    require(
        a.windows(2).all(|w| w[0].reference < w[1].reference),
        "reporting_refs_order",
    )?;
    for a in a {
        rf(&a.reference)?;
        require(a.bytes.len() <= MAX, "reporting_artifact_limit")?;
        require(
            codec::bytes_hash(&a.bytes) == a.reference.sha256,
            "reporting_artifact_mismatch",
        )?;
    }
    Ok(())
}
pub(super) fn receipt(r: &FixtureReceipt, b: &DeliveryBinding) -> Result<()> {
    require(
        r.kind == "fixture_receiver_receipt" && r.message_acceptance == "accepted",
        "reporting_fixture_receipt_kind",
    )?;
    id(&r.receipt_id)?;
    rf(&r.message_ref)?;
    if let Some(s) = &r.user_summary_ref {
        rf(s)?;
    }
    require(
        r.delivery_key == b.delivery_key
            && r.report_ref == b.report_ref
            && r.destination_ref == b.destination_ref,
        "reporting_fixture_receipt_binding",
    )
}
pub(super) fn report(r: &Report) -> Result<()> {
    require(
        r.contract == CONTRACT
            && !r.native_qualified
            && !r.automatic_delivery_supported
            && r.batch_ref == r.basis.batch_ref,
        "reporting_report_flags",
    )?;
    require(
        hash("basis", &r.basis)? == r.basis_sha256,
        "reporting_basis_digest",
    )?;
    require(
        hash(
            "summary-key",
            &json!({"batch_ref":r.batch_ref,"basis_sha256":r.basis_sha256,"summary_policy":r.basis.summary_policy}),
        )? == r.logical_summary_key,
        "reporting_summary_key",
    )?;
    require(
        super::projection::render(&r.basis)? == r.summary_utf8,
        "reporting_report_text",
    )?;
    if let Some(run) = &r.basis.run {
        fields(
            run,
            "run structural_composition_eligible blockers exclusions unchanged_parent_criteria_satisfied consumption native_qualified dispatch_eligible next_gate",
        )?;
        fields(
            &run["run"],
            "run_id owner epic_ref planning_ref composer_assignment_id required_contributions freshness_ms",
        )?;
        for v in run["exclusions"]
            .as_object()
            .ok_or(crate::Error("reporting_object"))?
            .values()
        {
            fields(v, "run_id assignment_id reason")?;
        }
        for v in run["consumption"]
            .as_object()
            .ok_or(crate::Error("reporting_object"))?
            .values()
        {
            fields(v, "run_id assignment_id assignment_revision result_ref")?;
        }
    }
    for row in &r.basis.rows {
        selection(&row.selection)?;
        require(
            row.source.source_manifest_ref == row.selection.source_manifest_ref,
            "reporting_source_binding",
        )?;
        match (&row.publication_ref, &row.publication) {
            (Some(reference), Some(p)) => {
                publication(p)?;
                require(
                    *reference == self::reference("handoff", p)?,
                    "reporting_publication_digest",
                )?;
            }
            (None, None) => (),
            _ => return Err(crate::Error("reporting_publication_pair")),
        }
        if let Some(a) = &row.assignment {
            fields(a, super::projection::ASSIGNMENT_FIELDS)?;
            fields(
                &a["declaration"],
                "run_id assignment_id purpose owner ticket_ref ticket_revision scope_ref context_ref inputs_ref",
            )?;
            if !a["worker_claim"].is_null() {
                fields(&a["worker_claim"], "evidence_class claim")?;
                fields(
                    &a["worker_claim"]["claim"],
                    "assignment_id attempt_id result_ref summary",
                )?;
            }
            if !a["capsule_operations"].is_null() {
                fields(&a["capsule_operations"], "reserve admit cancel")?;
                for key in ["reserve", "admit", "cancel"] {
                    let operation = &a["capsule_operations"][key];
                    if !operation.is_null() {
                        fields(
                            operation,
                            "caller operation request_id request_sha256 receipt_ref outcome evidence_class",
                        )?;
                    }
                }
            }
            for decision in a["decisions"]
                .as_array()
                .ok_or(crate::Error("reporting_array"))?
            {
                fields(
                    decision,
                    "contract authority_id run_id operation operator payload at_unix_ms valid_until_unix_ms evidence_observed_at_unix_ms supporting_verification_ref decision_ref",
                )?;
                fields(
                    &decision["payload"],
                    "assignment_id assignment_revision result_ref decision evidence_ref",
                )?;
            }
            if !a["observation"].is_null() {
                fields(
                    &a["observation"],
                    "contract caller reservation_ref admission_ref native_session_id native_task_id execution_id basis live_status state cancellation_ref local_termination terminal_cause result_ref",
                )?;
            }
        }
    }
    Ok(())
}
