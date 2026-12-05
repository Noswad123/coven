use super::{types::*, *};
use n::WireData;

pub(super) fn id(s: &str) -> Result<()> {
    require(
        !s.is_empty() && s.len() <= 128 && s.is_ascii(),
        "team_controller_schema",
    )
}
pub(super) fn digest(s: &str) -> Result<()> {
    require(
        s.len() == 64
            && s.bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
        "team_controller_schema",
    )
}
fn refs(values: &[ExactRef]) -> Result<()> {
    require(
        values.len() <= 256 && values.windows(2).all(|w| w[0] < w[1]),
        "team_controller_schema",
    )?;
    for r in values {
        r.validate()?;
    }
    Ok(())
}
impl Plan {
    pub fn decode(raw: &[u8]) -> Result<Self> {
        require(raw.len() <= MIB, "team_controller_storage_limit")?;
        let plan: Self = serde_json::from_value(n::parse_json(raw)?)?;
        plan.validate()?;
        Ok(plan)
    }
    pub fn validate(&self) -> Result<()> {
        for s in [
            &self.authority_id,
            &self.run_id,
            &self.coordination_authority_id,
        ] {
            id(s)?;
        }
        self.workspace_binding.validate()?;
        for r in [
            &self.owner_ref,
            &self.batch_ref,
            &self.authorized_batch_vector_ref,
            &self.selection_authority_ref,
            &self.profile_ref,
            &self.report_selection_ref,
        ] {
            r.validate()?;
        }
        let l = &self.limits;
        for (value, ceiling) in [
            (l.batch_ms, 240000),
            (l.control_call_ms, 3000),
            (l.admit_wait_ms, 75000),
            (l.stop_wait_ms, 5000),
            (l.start_wait_ms, 3000),
        ] {
            require(value > 0 && value <= ceiling, "team_controller_schema")?;
        }
        require(
            l.max_parallel_contributors == 2 && l.max_admissions == 4,
            "team_controller_schema",
        )?;
        require(
            self.roles.len() == 4 && self.roles.windows(2).all(|w| w[0].caller < w[1].caller),
            "team_controller_schema",
        )?;
        let mut keys = std::collections::BTreeSet::new();
        let mut stores = std::collections::BTreeSet::new();
        let mut purposes = [0; 3];
        for r in &self.roles {
            r.caller.validate()?;
            require(
                r.caller.run_id == self.run_id
                    && r.caller.authority_id == self.coordination_authority_id
                    && r.ticket_revision <= SAFE,
                "team_controller_binding",
            )?;
            for rf in [
                &r.ticket_ref,
                &r.scope_ref,
                &r.task_ref,
                &r.source_basis_ref,
                &r.store_binding_ref,
                &r.execution_authority_ref,
            ] {
                rf.validate()?;
            }
            id(&r.provider.provider_id)?;
            id(&r.provider.model_id)?;
            if let Some(r) = &r.provider.credential_ref {
                r.validate()?;
            }
            require(
                stores.insert(&r.store_binding_ref),
                "team_controller_binding",
            )?;
            for key in [&r.keys.reserve, &r.keys.admit, &r.keys.cancel] {
                id(key)?;
                require(keys.insert(key), "team_controller_binding")?;
            }
            purposes[match r.purpose {
                Purpose::Contribute => 0,
                Purpose::Compose => 1,
                Purpose::Verify => 2,
            }] += 1;
        }
        require(
            purposes == [2, 1, 1] && encode(self)?.len() <= MIB,
            "team_controller_schema",
        )
    }
}
impl Request {
    pub fn decode(raw: &[u8]) -> Result<Self> {
        require(raw.len() <= MIB, "team_controller_storage_limit")?;
        let r: Self = serde_json::from_value(n::parse_json(raw)?)?;
        request(&r.clone().into())?;
        Ok(r)
    }
}
pub(super) fn request(r: &JournalRequest) -> Result<()> {
    require(r.contract == CONTRACT, "team_controller_contract")?;
    id(&r.authority_id)?;
    id(&r.request_id)?;
    require(
        r.expected_revision <= SAFE && r.at_unix_ms <= SAFE && encode(r)?.len() <= MIB,
        "team_controller_schema",
    )?;
    match (&r.operation, &r.payload) {
        (JournalOperation::Run, JournalPayload::Run(p)) => p.plan_ref.validate(),
        (JournalOperation::Stop | JournalOperation::Reconcile, JournalPayload::Handle(p)) => {
            p.handle_ref.validate()
        }
        (JournalOperation::Checkpoint, JournalPayload::Checkpoint(p)) => {
            p.previous_checkpoint_ref.validate()?;
            checkpoint(&p.checkpoint)
        }
        _ => Err(crate::Error("team_controller_schema")),
    }
}
pub(super) fn checkpoint(c: &Checkpoint) -> Result<()> {
    require(
        c.contract == CONTRACT
            && c.revision > 0
            && c.revision <= SAFE
            && c.started_at_unix_ms <= c.deadline_unix_ms
            && c.deadline_unix_ms <= SAFE
            && c.deadline_unix_ms - c.started_at_unix_ms <= 240000,
        "team_controller_schema",
    )?;
    id(&c.authority_id)?;
    id(&c.next_gate)?;
    c.plan_ref.validate()?;
    for r in [&c.handle_ref, &c.owner_ref, &c.composition_vector_ref]
        .into_iter()
        .flatten()
    {
        r.validate()?;
    }
    require(
        c.roles.len() == 4
            && c.roles.windows(2).all(|w| w[0].caller < w[1].caller)
            && c.blockers.len() <= 256
            && c.blockers.windows(2).all(|w| w[0] < w[1]),
        "team_controller_schema",
    )?;
    for b in &c.blockers {
        id(b)?;
    }
    refs(&c.report_intent_refs)?;
    for r in &c.roles {
        r.caller.validate()?;
        require(r.assignment_revision <= SAFE, "team_controller_schema")?;
        for rf in [
            &r.reservation_ref,
            &r.admission_ref,
            &r.seal_ref,
            &r.result_artifact_ref,
            &r.consumption_ref,
            &r.verification_ref,
            &r.human_decision_ref,
        ]
        .into_iter()
        .flatten()
        {
            rf.validate()?;
        }
        refs(&r.evidence_refs)?;
        for (op, kind) in [
            (&r.operations.reserve, NativeOperation::Reserve),
            (&r.operations.admit, NativeOperation::Admit),
            (&r.operations.cancel, NativeOperation::Cancel),
        ] {
            if let Some(op) = op {
                require(
                    op.operation == kind
                        && op.request_id == op.request_ref.id
                        && op.request_sha256 == op.request_ref.sha256,
                    "team_controller_binding",
                )?;
                id(&op.request_id)?;
                digest(&op.request_sha256)?;
                op.request_ref.validate()?;
                op.prepared_ref.validate()?;
                for rf in [&op.claim_ref, &op.receipt_ref].into_iter().flatten() {
                    rf.validate()?;
                }
            }
        }
        if let Some(s) = &r.selection {
            crate::coordination::native::validate_selection_data(s)?;
        }
    }
    Ok(())
}
pub(super) fn record(r: &Record, plan: &Plan) -> Result<()> {
    request(&r.request)?;
    checkpoint(&r.checkpoint)?;
    require(
        r.checkpoint.plan_ref == reference(Domain::Plan, plan)?
            && r.checkpoint.authority_id == plan.authority_id
            && r.checkpoint
                .roles
                .iter()
                .zip(&plan.roles)
                .all(|(a, b)| a.caller == b.caller),
        "team_controller_binding",
    )?;
    if let Some(h) = &r.handle {
        id(&h.owner_generation)?;
        require(
            h.contract == CONTRACT
                && h.authority_id == plan.authority_id
                && h.run_id == plan.run_id
                && h.plan_ref == r.checkpoint.plan_ref
                && r.checkpoint.handle_ref == Some(reference(Domain::Handle, h)?),
            "team_controller_binding",
        )?;
    }
    if let Some(c) = &r.claim {
        c.handle_ref.validate()?;
        c.request_ref.validate()?;
        c.profile_ref.validate()?;
        digest(&c.request_sha256)?;
        digest(&c.secret_sha256)?;
        require(
            r.checkpoint.handle_ref.as_ref() == Some(&c.handle_ref)
                && c.request_sha256 == c.request_ref.sha256
                && (c.kind == ClaimKind::Cancel) == c.cleanup_scope_ref.is_some(),
            "team_controller_binding",
        )?;
        for rf in [&c.store_binding_ref, &c.cleanup_scope_ref]
            .into_iter()
            .flatten()
        {
            rf.validate()?;
        }
        if c.kind == ClaimKind::Start {
            require(
                c.profile_ref == plan.profile_ref
                    && c.caller.is_none()
                    && c.store_binding_ref.is_none()
                    && c.assignment_revision.is_none()
                    && c.request_ref == reference(Domain::Request, &r.request)?
                    && r.request.operation == JournalOperation::Run,
                "team_controller_binding",
            )?;
        } else {
            let caller = c
                .caller
                .as_ref()
                .ok_or(crate::Error("team_controller_binding"))?;
            let role = plan
                .roles
                .iter()
                .find(|r| r.caller == *caller)
                .ok_or(crate::Error("team_controller_binding"))?;
            require(
                c.store_binding_ref.as_ref() == Some(&role.store_binding_ref)
                    && c.assignment_revision.is_some_and(|v| v <= SAFE),
                "team_controller_binding",
            )?;
        }
    }
    if let Some(o) = &r.owner {
        o.handle_ref.validate()?;
        o.host_binding_ref.validate()?;
        o.start_claim_ref.validate()?;
        digest(&o.ready_binding_sha256)?;
        require(
            r.checkpoint.handle_ref.as_ref() == Some(&o.handle_ref)
                && r.checkpoint.owner_ref == Some(reference(Domain::Owner, o)?),
            "team_controller_binding",
        )?;
    }
    if let Some(s) = &r.cleanup_scope {
        s.handle_ref.validate()?;
        s.batch_ref.validate()?;
        s.cancellation_authority_ref.validate()?;
        id(&s.generation)?;
        require(
            r.checkpoint.handle_ref.as_ref() == Some(&s.handle_ref)
                && s.batch_ref == plan.batch_ref
                && s.issued_at_unix_ms < s.deadline_unix_ms
                && s.deadline_unix_ms <= SAFE
                && s.deadline_unix_ms - s.issued_at_unix_ms <= 240000,
            "team_controller_binding",
        )?;
    }
    Ok(())
}
