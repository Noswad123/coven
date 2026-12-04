use super::*;
use n::{WireData, wire::*};

pub(super) fn id(id: &str) -> Result<()> {
    require(
        !id.is_empty() && id.len() <= 128 && id.bytes().all(|b| (33..=126).contains(&b)),
        "schema_invalid",
    )
}
pub(super) fn digest(s: &str) -> Result<()> {
    require(
        s.len() == 64
            && s.bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
        "schema_invalid",
    )
}
pub(super) fn prepare(p: &types::Prepare) -> Result<()> {
    p.report.validate()?;
    p.receive.validate()?;
    let r = &p.receive;
    require(
        r.report_ref
            == n::reference(
                n::Domain::Reporting(n::ReportingDomain::Report),
                &serde_json::to_value(&p.report)?,
                &p.report.logical_summary_key,
            )?
            && r.basis_sha256 == p.report.basis_sha256
            && r.logical_summary_key == p.report.logical_summary_key
            && r.report_utf8 == p.report.summary_utf8
            && r.batch_ref == p.report.batch_ref
            && r.summary_policy == p.report.summary_policy
            && r.authorized_batch_vector_ref == p.report.basis.authorized_batch_vector_ref
            && p.report.basis.rows.iter().all(|row| {
                row.caller.authority_id == r.sender.controller_authority_id
                    && row.caller.run_id == r.sender.run_id
            }),
        "binding_mismatch",
    )
}
pub(super) fn request(r: &types::Request) -> Result<()> {
    require(r.contract == CONTRACT, "unsupported_contract")?;
    id(&r.authority_id)?;
    id(&r.request_id)?;
    require(
        r.expected_revision <= SAFE && r.at_unix_ms <= SAFE,
        "schema_invalid",
    )?;
    match &r.operation {
        Operation::Prepare(p) => prepare(p)?,
        Operation::Claim(p) | Operation::Reconcile(p) => p.intent_ref.validate()?,
        Operation::Record(p) => {
            p.intent_ref.validate()?;
            if let Some(e) = &p.evidence_ref {
                e.validate()?;
            }
            require(
                (p.state == RecordState::Received) == p.evidence_ref.is_some(),
                "schema_invalid",
            )?;
        }
    }
    encode(r)?;
    Ok(())
}
pub(super) fn intent(i: &Intent) -> Result<()> {
    prepare(&types::Prepare {
        report: i.report.clone(),
        receive: i.receive.clone(),
    })?;
    require(
        i.binding_sha256 == n_hash(n::DeliveryDomain::Binding, &i.receive)?
            && i.evidence_refs.len() <= 256
            && i.evidence_refs.windows(2).all(|w| w[0] < w[1]),
        "binding_mismatch",
    )?;
    for r in &i.evidence_refs {
        r.validate()?;
        require(r.id == r.sha256, "binding_mismatch")?;
    }
    if let Some(c) = &i.claim {
        id(&c.owner_generation)?;
        digest(&c.secret_sha256)?;
        require(
            c.intent_ref == i.reference()? && i.state != State::Prepared,
            "binding_mismatch",
        )?;
    }
    require(
        !matches!(i.state, State::Claimed | State::Received) || i.claim.is_some(),
        "binding_mismatch",
    )?;
    require(
        i.state != State::Received || !i.evidence_refs.is_empty(),
        "binding_mismatch",
    )
}
pub(super) fn receipt(r: &types::Receipt) -> Result<()> {
    require(
        r.contract == CONTRACT && r.revision >= 1 && r.revision <= SAFE,
        "schema_invalid",
    )?;
    id(&r.authority_id)?;
    id(&r.request_id)?;
    digest(&r.request_sha256)?;
    require(
        match r.outcome {
            Outcome::Recorded => r.reason.is_none() && r.record_ref.is_some(),
            Outcome::Rejected => r.reason.is_some() && r.record_ref.is_none(),
        },
        "schema_invalid",
    )?;
    if let Some(reference) = &r.record_ref {
        reference.validate()?;
    }
    Ok(())
}

pub(super) fn evidence(e: &Evidence, receive: &Receive) -> Result<()> {
    e.selector.validate()?;
    e.receipt.validate()?;
    e.profile_ref.validate()?;
    require(e.verified_at_unix_ms <= SAFE, "schema_invalid")?;
    let receipt = &e.receipt;
    require(
        e.selector.receiver_id == receive.destination.receiver_id
            && e.selector.delivery_key == receive.delivery_key
            && e.selector.expected_binding_sha256 == n_hash(n::DeliveryDomain::Binding, receive)?
            && receipt.receiver_id == e.selector.receiver_id
            && receipt.delivery_key == receive.delivery_key
            && receipt.binding_sha256 == e.selector.expected_binding_sha256
            && receipt.report_ref == receive.report_ref
            && receipt.report_sha256 == receive.report_sha256
            && receipt.report_bytes == receive.report_bytes
            && receipt.batch_ref == receive.batch_ref
            && receipt.authorized_batch_vector_ref == receive.authorized_batch_vector_ref
            && receipt.destination_ref == receive.destination_ref
            && receipt.consent_ref == receive.consent_ref
            && receipt.policy_sha256 == n_hash(n::DeliveryDomain::Policy, &receive.policy)?
            && receipt.message.session_id == receive.destination.session_id,
        "binding_mismatch",
    )?;
    if let Some(s) = &e.status {
        s.validate()?;
        require(
            s.receiver_id == receipt.receiver_id
                && s.delivery_key == receipt.delivery_key
                && s.binding_sha256 == receipt.binding_sha256
                && s.receipt_ref
                    == n::reference(
                        n::Domain::Delivery(n::DeliveryDomain::Receipt),
                        &serde_json::to_value(receipt)?,
                        &receipt.receipt_id,
                    )?
                && s.scheduling.acceptance_owner_generation == receipt.acceptance_owner_generation
                && s.scheduling
                    .runtime_id
                    .as_ref()
                    .is_none_or(|r| *r == receive.destination.runtime_id),
            "binding_mismatch",
        )?;
        if let Some(p) = &s.summary.publication {
            require(
                p.parent_message_id == receipt.message.message_id
                    && p.session_id == receipt.message.session_id
                    && p.delivery_key == receipt.delivery_key,
                "binding_mismatch",
            )?;
        }
    }
    Ok(())
}

pub(super) fn frame(f: &Frame) -> Result<()> {
    require(
        f.contract == CONTRACT
            && f.revision >= 1
            && f.revision <= SAFE
            && f.at_unix_ms <= SAFE
            && (f.revision == 1) == f.previous_ref.is_none(),
        "schema_invalid",
    )?;
    id(&f.authority_id)?;
    f.request_ref.validate()?;
    require(f.request_ref.id == f.request_ref.sha256, "binding_mismatch")?;
    if let Some(r) = &f.previous_ref {
        r.validate()?;
        require(r.id == r.sha256, "binding_mismatch")?;
    }
    match f.phase {
        Phase::Stage => {
            require(f.stage_ref.is_none(), "schema_invalid")?;
            let r = f.record.as_ref().ok_or(crate::Error("schema_invalid"))?;
            let receipt = f.receipt.as_ref().ok_or(crate::Error("schema_invalid"))?;
            request(&r.request)?;
            intent(&r.intent)?;
            self::receipt(receipt)?;
            require(
                r.request.authority_id == f.authority_id
                    && receipt.authority_id == f.authority_id
                    && receipt.request_id == r.request.request_id
                    && receipt.revision == f.revision
                    && (receipt.outcome == Outcome::Rejected
                        || r.request.expected_revision == f.revision - 1)
                    && (if receipt.outcome == Outcome::Rejected {
                        r.request.at_unix_ms <= f.at_unix_ms
                    } else {
                        r.request.at_unix_ms == f.at_unix_ms
                    })
                    && reference(Domain::Request, &r.request)? == f.request_ref
                    && receipt.request_sha256 == f.request_ref.sha256
                    && (receipt.outcome != Outcome::Recorded
                        || receipt.record_ref == Some(reference(Domain::Record, r)?)),
                "binding_mismatch",
            )?;
            match &r.request.operation {
                Operation::Prepare(p) => require(
                    r.intent.report == p.report && r.intent.receive == p.receive,
                    "binding_mismatch",
                )?,
                Operation::Claim(p) | Operation::Reconcile(p) => {
                    require(p.intent_ref == r.intent.reference()?, "binding_mismatch")?
                }
                Operation::Record(p) => {
                    require(
                        p.intent_ref == r.intent.reference()?
                            && p.evidence_ref
                                == r.evidence
                                    .as_ref()
                                    .map(|e| reference(Domain::Evidence, e))
                                    .transpose()?,
                        "binding_mismatch",
                    )?;
                }
            }
            if let Some(e) = &r.evidence {
                evidence(e, &r.intent.receive)?;
                require(
                    r.intent
                        .evidence_refs
                        .contains(&reference(Domain::Evidence, e)?),
                    "binding_mismatch",
                )?;
            }
        }
        Phase::Confirm => {
            require(
                f.record.is_none()
                    && f.receipt.is_none()
                    && f.stage_ref.is_some()
                    && f.stage_ref == f.previous_ref,
                "schema_invalid",
            )?;
            let stage = f.stage_ref.as_ref().unwrap();
            stage.validate()?;
            require(stage.id == stage.sha256, "binding_mismatch")?;
        }
    }
    encode(f)?;
    Ok(())
}
