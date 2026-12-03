use super::{DELIVERY, REPORTING, codec::*, wire::*};
use crate::{Result, error::require};

macro_rules! schema {
    ($ty:ty, $ns:ident, |$s:ident| $body:block) => {
        impl sealed::Sealed for $ty {}
        impl WireData for $ty {
            const NAMESPACE: Namespace = Namespace::$ns;
            fn validate(&$s) -> Result<()> $body
        }
    };
}
fn yes(value: bool) -> Result<()> {
    require(value, "native_delivery_schema")
}
pub(super) fn binding(value: bool) -> Result<()> {
    require(value, "native_delivery_binding")
}
pub(super) fn id(s: &str) -> Result<()> {
    yes(!s.is_empty() && s.len() <= 128 && s.bytes().all(|b| (0x21..=0x7e).contains(&b)))
}
fn hex(s: &str, n: usize) -> Result<()> {
    yes(s.len() == n
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)))
}
fn digest(s: &str) -> Result<()> {
    hex(s, 64)
}
fn uuid(s: &str) -> Result<()> {
    yes(s.len() == 36)?;
    for (i, b) in s.bytes().enumerate() {
        yes(if [8, 13, 18, 23].contains(&i) {
            b == b'-'
        } else {
            b.is_ascii_digit() || (b'a'..=b'f').contains(&b)
        })?;
    }
    Ok(())
}
fn native(s: &str, prefix: &str) -> Result<()> {
    id(s)?;
    yes(s.starts_with(prefix) && s.len() > prefix.len())
}
fn uint(n: u64) -> Result<()> {
    yes(n <= SAFE)
}
fn positive(n: u64) -> Result<()> {
    uint(n)?;
    yes(n >= 1)
}
fn u64s(s: &str) -> Result<()> {
    yes(!s.is_empty()
        && (s == "0" || !s.starts_with('0'))
        && s.bytes().all(|b| b.is_ascii_digit()))?;
    yes(s.parse::<u64>().is_ok())
}
fn text(s: &str, max: usize) -> Result<()> {
    require(s.len() <= max, "native_delivery_text_limit")
}
fn ordinary(s: &str) -> Result<()> {
    text(s, 16384)
}
fn payload(s: &str, report: bool) -> Result<()> {
    text(s, 65536)?;
    yes(!s.is_empty())?;
    if report {
        yes(!s.chars().any(|c| {
            ((c as u32) < 32 && !matches!(c, '\t' | '\n' | '\r'))
                || ('\u{7f}'..='\u{9f}').contains(&c)
        }))?;
    }
    Ok(())
}
fn one(s: &str, values: &str) -> Result<()> {
    yes(values.split_whitespace().any(|v| v == s))
}
fn path(s: &str) -> Result<()> {
    ordinary(s)?;
    yes(s.starts_with('/') && !s.contains('\\') && !s.chars().any(char::is_control))?;
    yes(s == "/"
        || s[1..]
            .split('/')
            .all(|p| !p.is_empty() && p != "." && p != ".."))
}
fn list<T: WireData>(items: &[T], max: usize) -> Result<()> {
    yes(items.len() <= max)?;
    for v in items {
        v.validate()?;
    }
    Ok(())
}
fn optional<T: WireData>(v: &Option<T>) -> Result<()> {
    if let Some(v) = v {
        v.validate()?;
    }
    Ok(())
}
fn refs(items: &[ExactRef]) -> Result<()> {
    list(items, 256)?;
    yes(items.windows(2).all(|w| w[0] < w[1]))
}
fn blockers(items: &[String]) -> Result<()> {
    yes(items.len() <= 64)?;
    for s in items {
        ordinary(s)?;
    }
    Ok(())
}
fn interval(start: u64, end: u64) -> Result<()> {
    uint(start)?;
    uint(end)?;
    yes(start < end)
}
fn dest_ref(r: &ExactRef) -> Result<()> {
    r.validate()?;
    digest(&r.id)?;
    binding(r.id == r.sha256)
}
fn purpose(s: &str) -> Result<()> {
    one(s, "contribute compose verify")
}
fn reason(s: &str) -> Result<()> {
    one(
        s,
        "consent_unavailable destination_mismatch configuration_mismatch ownership_unavailable provider_failed policy_violation timeout cancelled output_invalid storage_uncertain owner_lost automatic_unavailable",
    )
}
fn reason_state(value: &Option<String>, required: bool) -> Result<()> {
    yes(value.is_some() == required)?;
    if let Some(v) = value {
        reason(v)?;
    }
    Ok(())
}
pub(super) fn typed_ref<T: serde::Serialize>(
    domain: Domain,
    value: &T,
    id: &str,
) -> Result<ExactRef> {
    Ok(ExactRef {
        id: id.into(),
        sha256: hash(domain, value)?,
    })
}
pub(super) fn raw_text(s: &str, count: u64, sha: &str, report: bool) -> Result<()> {
    payload(s, report)?;
    uint(count)?;
    digest(sha)?;
    binding(count == s.len() as u64 && sha == raw_sha256(s.as_bytes()))
}

schema!(ExactRef, Reporting, |self| {
    id(&self.id)?;
    digest(&self.sha256)
});
schema!(Caller, Reporting, |self| {
    for s in [
        &self.authority_id,
        &self.run_id,
        &self.assignment_id,
        &self.attempt_id,
    ] {
        id(s)?;
    }
    Ok(())
});
schema!(Sender, Reporting, |self| {
    id(&self.controller_authority_id)?;
    id(&self.run_id)
});
schema!(Workspace, Reporting, |self| {
    hex(&self.workspace_id, 32)?;
    hex(&self.epoch_id, 32)
});
schema!(AuthorizedRole, Reporting, |self| {
    self.caller.validate()?;
    purpose(&self.purpose)?;
    self.task_ref.validate()?;
    self.source_constraints_ref.validate()?;
    one(&self.action_ceiling, "read_only")
});
schema!(AuthorizedVector, Reporting, |self| {
    one(&self.contract, REPORTING)?;
    self.sender.validate()?;
    self.workspace_binding.validate()?;
    list(&self.roles, 4)?;
    yes(self.roles.len() == 4)?;
    yes(self.roles.windows(2).all(|w| w[0].caller < w[1].caller))?;
    for (p, n) in [("contribute", 2), ("compose", 1), ("verify", 1)] {
        yes(self.roles.iter().filter(|r| r.purpose == p).count() == n)?;
    }
    for r in &self.roles {
        binding(
            r.caller.authority_id == self.sender.controller_authority_id
                && r.caller.run_id == self.sender.run_id,
        )?;
    }
    Ok(())
});
schema!(Batch, Reporting, |self| {
    one(&self.contract, REPORTING)?;
    self.sender.validate()?;
    self.authorized_batch_vector_ref.validate()
});
schema!(SummaryPolicy, Reporting, |self| {
    one(&self.trigger, "each_material_change")?;
    one(&self.renderer, "actionable-v1")?;
    yes(self.max_report_bytes == 65536)
});
schema!(ClaimCheck, Reporting, |self| {
    id(&self.name)?;
    one(&self.claimed_outcome, "passed failed not_run")?;
    refs(&self.evidence_refs)
});
schema!(Claim, Reporting, |self| {
    one(&self.claimed_status, "submitted partial blocked failed")?;
    ordinary(&self.summary)?;
    list(&self.reported_checks, 64)?;
    yes(self
        .reported_checks
        .windows(2)
        .all(|w| w[0].name < w[1].name))?;
    blockers(&self.blockers)?;
    ordinary(&self.next_gate)
});
schema!(Row, Reporting, |self| {
    self.caller.validate()?;
    purpose(&self.purpose)?;
    uint(self.assignment_revision)?;
    one(
        &self.phase,
        "pending reserved running submitted partial blocked failed unknown terminated excluded",
    )?;
    one(&self.freshness, "unestablished fresh stale future")?;
    one(
        &self.source_state,
        "current missing denied mismatch unestablished",
    )?;
    optional(&self.source_manifest_ref)?;
    optional(&self.candidate_seal_ref)?;
    optional(&self.result_artifact_ref)?;
    optional(&self.claim)?;
    refs(&self.verification_refs)?;
    refs(&self.human_decision_refs)?;
    blockers(&self.blockers)?;
    ordinary(&self.next_gate)
});
schema!(Basis, Reporting, |self| {
    self.batch_ref.validate()?;
    self.authorized_batch_vector_ref.validate()?;
    optional(&self.composition_vector_ref)?;
    list(&self.rows, 4)?;
    yes(self.rows.len() == 4)?;
    yes(self.rows.windows(2).all(|w| w[0].caller < w[1].caller))?;
    for (p, n) in [("contribute", 2), ("compose", 1), ("verify", 1)] {
        yes(self.rows.iter().filter(|r| r.purpose == p).count() == n)?;
    }
    for r in &self.rows {
        binding(
            r.caller.authority_id == self.rows[0].caller.authority_id
                && r.caller.run_id == self.rows[0].caller.run_id,
        )?;
    }
    blockers(&self.blockers)?;
    ordinary(&self.next_gate)
});
schema!(SummaryKey, Reporting, |self| {
    self.batch_ref.validate()?;
    digest(&self.basis_sha256)?;
    self.summary_policy.validate()
});
schema!(Report, Reporting, |self| {
    one(&self.contract, REPORTING)?;
    self.batch_ref.validate()?;
    digest(&self.basis_sha256)?;
    digest(&self.logical_summary_key)?;
    self.basis.validate()?;
    self.summary_policy.validate()?;
    payload(&self.summary_utf8, true)?;
    binding(self.batch_ref == self.basis.batch_ref)?;
    binding(self.basis_sha256 == hash(Domain::Reporting(ReportingDomain::Basis), &self.basis)?)?;
    binding(
        self.logical_summary_key
            == hash(
                Domain::Reporting(ReportingDomain::SummaryKey),
                &SummaryKey {
                    batch_ref: self.batch_ref.clone(),
                    basis_sha256: self.basis_sha256.clone(),
                    summary_policy: self.summary_policy.clone(),
                },
            )?,
    )
});
schema!(Contribution, Reporting, |self| {
    self.caller.validate()?;
    uint(self.assignment_revision)?;
    for r in [
        &self.seal_ref,
        &self.result_artifact_ref,
        &self.source_manifest_ref,
        &self.consumption_ref,
    ] {
        r.validate()?;
    }
    Ok(())
});
schema!(Exclusion, Reporting, |self| {
    id(&self.assignment_id)?;
    self.decision_ref.validate()?;
    ordinary(&self.reason)
});
schema!(CompositionVector, Reporting, |self| {
    one(&self.contract, REPORTING)?;
    id(&self.run_id)?;
    self.composer_caller.validate()?;
    uint(self.composer_revision)?;
    binding(self.run_id == self.composer_caller.run_id)?;
    list(&self.contributions, 256)?;
    list(&self.exclusions, 256)?;
    yes(self
        .contributions
        .windows(2)
        .all(|w| w[0].caller < w[1].caller))?;
    yes(self
        .exclusions
        .windows(2)
        .all(|w| w[0].assignment_id < w[1].assignment_id))?;
    for c in &self.contributions {
        binding(
            c.caller.authority_id == self.composer_caller.authority_id
                && c.caller.run_id == self.run_id,
        )?;
        binding(
            !self
                .exclusions
                .iter()
                .any(|e| e.assignment_id == c.caller.assignment_id),
        )?;
    }
    Ok(())
});

schema!(Configuration, Delivery, |self| {
    id(&self.agent)?;
    id(&self.provider_id)?;
    id(&self.model_id)?;
    one(&self.variant, "default")
});
schema!(ConnectionDescriptor, Delivery, |self| {
    one(&self.kind, "bundled_openai_compatible_apikey_v1")?;
    for r in [
        &self.adapter_build_ref,
        &self.sdk_build_ref,
        &self.credential_ref,
        &self.provenance_ref,
    ] {
        r.validate()?;
    }
    id(&self.model_id)?;
    text(&self.endpoint, 2048)?;
    yes(self.endpoint.starts_with("https://")
        && !self
            .endpoint
            .chars()
            .any(|c| c.is_control() || c.is_whitespace()))?;
    let url = reqwest::Url::parse(&self.endpoint)
        .map_err(|_| crate::Error("native_delivery_endpoint"))?;
    yes(url.has_host()
        && url.username().is_empty()
        && url.password().is_none()
        && url.query().is_none()
        && url.fragment().is_none())?;
    yes(!self.endpoint[8..]
        .split('/')
        .next()
        .unwrap_or_default()
        .contains('@'))
});
impl Policy {
    /// Fixed wire data, not an executable permission ceiling or capability.
    pub fn report_only() -> Self {
        Self {
            kind: "report_only_v1".into(),
            tools: "none".into(),
            actions: "summary_only".into(),
            transport: "bundled_openai_compatible_apikey_v1".into(),
            provider_turns: 1,
            retries: 0,
            max_duration_ms: 60000,
            max_output_tokens: 4096,
            max_summary_bytes: 65536,
            context: "selected_report_only".into(),
        }
    }
}
schema!(Policy, Delivery, |self| {
    yes(*self == Self::report_only())
});
schema!(Destination, Delivery, |self| {
    one(&self.kind, "djinn_native_report_v1")?;
    uuid(&self.receiver_id)?;
    path(&self.directory)?;
    u64s(&self.directory_device)?;
    u64s(&self.directory_inode)?;
    path(&self.socket)?;
    text(&self.socket, 100)?;
    u64s(&self.socket_device)?;
    u64s(&self.socket_inode)?;
    uuid(&self.runtime_id)?;
    native(&self.session_id, "ses_")?;
    id(&self.project_id)?;
    uuid(&self.context_generation)?;
    one(&self.channel, "legacy_full_tui")?;
    digest(&self.configuration_sha256)?;
    digest(&self.connection_sha256)
});
schema!(Grant, Delivery, |self| {
    uuid(&self.receiver_id)?;
    self.sender.validate()?;
    self.batch_ref.validate()?;
    self.authorized_batch_vector_ref.validate()?;
    self.summary_policy.validate()?;
    dest_ref(&self.destination_ref)?;
    for d in [
        &self.policy_sha256,
        &self.configuration_sha256,
        &self.connection_sha256,
    ] {
        digest(d)?;
    }
    interval(self.not_before_unix_ms, self.expires_at_unix_ms)
});
schema!(ConsentRecord, Delivery, |self| {
    uuid(&self.consent_id)?;
    positive(self.generation)?;
    self.grant.validate()
});
schema!(Revocation, Delivery, |self| {
    self.consent_ref.validate()?;
    uint(self.revoked_at_unix_ms)
});
schema!(ReadAuthority, Delivery, |self| {
    uuid(&self.read_id)?;
    positive(self.generation)?;
    uuid(&self.receiver_id)?;
    self.sender.validate()?;
    digest(&self.delivery_key)?;
    digest(&self.binding_sha256)?;
    interval(self.not_before_unix_ms, self.expires_at_unix_ms)
});
schema!(Capabilities, Delivery, |self| {
    one(&self.contract, DELIVERY)?;
    uuid(&self.receiver_id)?;
    yes(self.max_report_bytes == 65536)?;
    binding(!self.automatic_report || self.receive)
});
schema!(DeliveryKey, Delivery, |self| {
    digest(&self.logical_summary_key)?;
    dest_ref(&self.destination_ref)
});
schema!(Receive, Delivery, |self| {
    one(&self.contract, DELIVERY)?;
    for d in [
        &self.delivery_key,
        &self.logical_summary_key,
        &self.basis_sha256,
    ] {
        digest(d)?;
    }
    for r in [
        &self.report_ref,
        &self.batch_ref,
        &self.authorized_batch_vector_ref,
        &self.consent_ref,
    ] {
        r.validate()?;
    }
    self.sender.validate()?;
    self.summary_policy.validate()?;
    self.destination.validate()?;
    self.policy.validate()?;
    raw_text(
        &self.report_utf8,
        self.report_bytes,
        &self.report_sha256,
        true,
    )?;
    binding(self.report_ref.id == self.logical_summary_key)?;
    let d = hash(
        Domain::Delivery(DeliveryDomain::Destination),
        &self.destination,
    )?;
    binding(
        self.destination_ref
            == (ExactRef {
                id: d.clone(),
                sha256: d,
            }),
    )?;
    binding(
        self.logical_summary_key
            == hash(
                Domain::Reporting(ReportingDomain::SummaryKey),
                &SummaryKey {
                    batch_ref: self.batch_ref.clone(),
                    basis_sha256: self.basis_sha256.clone(),
                    summary_policy: self.summary_policy.clone(),
                },
            )?,
    )?;
    binding(
        self.delivery_key
            == hash(
                Domain::Delivery(DeliveryDomain::DeliveryKey),
                &DeliveryKey {
                    logical_summary_key: self.logical_summary_key.clone(),
                    destination_ref: self.destination_ref.clone(),
                },
            )?,
    )
});
schema!(Selector, Delivery, |self| {
    one(&self.contract, DELIVERY)?;
    uuid(&self.receiver_id)?;
    digest(&self.delivery_key)?;
    digest(&self.expected_binding_sha256)?;
    self.read_authorization_ref.validate()
});
schema!(Message, Delivery, |self| {
    native(&self.session_id, "ses_")?;
    native(&self.message_id, "msg_")?;
    yes(self.part_ids.len() == 1)?;
    native(&self.part_ids[0], "prt_")?;
    digest(&self.message_sha256)
});
schema!(EventRange, Delivery, |self| {
    native(&self.aggregate_id, "ses_")?;
    positive(self.first_seq)?;
    uint(self.last_seq)?;
    binding(self.last_seq == self.first_seq + 1)
});
schema!(Receipt, Delivery, |self| {
    one(&self.contract, DELIVERY)?;
    uuid(&self.receipt_id)?;
    uuid(&self.receiver_id)?;
    for d in [
        &self.delivery_key,
        &self.binding_sha256,
        &self.report_sha256,
        &self.policy_sha256,
    ] {
        digest(d)?;
    }
    for r in [
        &self.report_ref,
        &self.batch_ref,
        &self.authorized_batch_vector_ref,
        &self.consent_ref,
    ] {
        r.validate()?;
    }
    dest_ref(&self.destination_ref)?;
    digest(&self.report_ref.id)?;
    binding(
        self.delivery_key
            == hash(
                Domain::Delivery(DeliveryDomain::DeliveryKey),
                &DeliveryKey {
                    logical_summary_key: self.report_ref.id.clone(),
                    destination_ref: self.destination_ref.clone(),
                },
            )?,
    )?;
    yes((1..=65536).contains(&self.report_bytes))?;
    uuid(&self.acceptance_owner_generation)?;
    self.message.validate()?;
    self.event_range.validate()?;
    binding(self.event_range.aggregate_id == self.message.session_id)?;
    uint(self.accepted_at_unix_ms)
});
schema!(Scheduling, Delivery, |self| {
    one(
        &self.state,
        "intent waiting_idle claimed scheduled blocked unknown",
    )?;
    uuid(&self.acceptance_owner_generation)?;
    for id in [&self.claim_id, &self.runtime_id].into_iter().flatten() {
        uuid(id)?;
    }
    binding(self.claim_id.is_some() == self.runtime_id.is_some())?;
    if matches!(self.state.as_str(), "intent" | "waiting_idle") {
        binding(self.claim_id.is_none())?;
    }
    if matches!(self.state.as_str(), "claimed" | "scheduled") {
        binding(self.claim_id.is_some())?;
    }
    reason_state(
        &self.reason,
        matches!(self.state.as_str(), "blocked" | "unknown"),
    )
});
schema!(Turn, Delivery, |self| {
    one(
        &self.state,
        "not_observed observed finished failed cancelled unknown",
    )?;
    if let Some(v) = &self.turn_id {
        uuid(v)?;
    }
    if let Some(v) = &self.assistant_message_id {
        native(v, "msg_")?;
    }
    binding(self.turn_id.is_some() == self.assistant_message_id.is_some())?;
    if matches!(self.state.as_str(), "observed" | "finished") {
        binding(self.turn_id.is_some())?;
    }
    reason_state(
        &self.reason,
        matches!(self.state.as_str(), "failed" | "cancelled" | "unknown"),
    )
});
schema!(Summary, Delivery, |self| {
    one(&self.state, "unestablished published")?;
    binding(self.publication_ref.is_some() == self.publication.is_some())?;
    binding((self.state == "published") == self.publication.is_some())?;
    if let (Some(r), Some(p)) = (&self.publication_ref, &self.publication) {
        r.validate()?;
        p.validate()?;
        binding(
            *r == typed_ref(
                Domain::Delivery(DeliveryDomain::Summary),
                p.as_ref(),
                &p.publication_id,
            )?,
        )?;
    }
    Ok(())
});
schema!(Status, Delivery, |self| {
    one(&self.contract, DELIVERY)?;
    uuid(&self.receiver_id)?;
    digest(&self.delivery_key)?;
    digest(&self.binding_sha256)?;
    positive(self.revision)?;
    self.receipt_ref.validate()?;
    one(&self.message_presence, "complete missing mismatch")?;
    self.scheduling.validate()?;
    self.turn.validate()?;
    self.summary.validate()?;
    binding(self.scheduling.claim_id.is_some() == self.turn.turn_id.is_some())?;
    binding((self.turn.state == "finished") == (self.summary.state == "published"))?;
    if let Some(p) = &self.summary.publication {
        binding(
            p.delivery_key == self.delivery_key
                && Some(&p.turn_id) == self.turn.turn_id.as_ref()
                && Some(&p.assistant_message_id) == self.turn.assistant_message_id.as_ref(),
        )?;
    }
    Ok(())
});
schema!(Publication, Delivery, |self| {
    one(&self.contract, DELIVERY)?;
    uuid(&self.publication_id)?;
    digest(&self.delivery_key)?;
    uuid(&self.turn_id)?;
    native(&self.session_id, "ses_")?;
    native(&self.assistant_message_id, "msg_")?;
    native(&self.parent_message_id, "msg_")?;
    raw_text(
        &self.summary_utf8,
        self.summary_bytes,
        &self.summary_sha256,
        false,
    )?;
    digest(&self.message_sha256)?;
    uint(self.published_at_unix_ms)
});
schema!(WireError, Delivery, |self| {
    one(
        &self.code,
        "invalid_request unsupported_contract unsupported_receiver unauthorized receiver_mismatch destination_mismatch runtime_mismatch session_unavailable configuration_mismatch consent_unavailable consent_expired consent_revoked policy_unsupported hash_mismatch key_conflict capacity_exhausted storage_unavailable storage_inconsistent commit_unknown",
    )?;
    one(&self.delivery, "rejected unknown")?;
    binding((self.code == "commit_unknown") == (self.delivery == "unknown"))?;
    optional(&self.receipt_ref)?;
    binding(self.code != "key_conflict" || self.receipt_ref.is_some())
});
schema!(Success, Delivery, |self| {
    match self {
        Self::Received {
            receipt_ref,
            receipt,
            status,
        } => {
            receipt_ref.validate()?;
            receipt.validate()?;
            status.validate()?;
            binding(
                *receipt_ref
                    == typed_ref(
                        Domain::Delivery(DeliveryDomain::Receipt),
                        receipt.as_ref(),
                        &receipt.receipt_id,
                    )?,
            )?;
            binding(
                status.receipt_ref == *receipt_ref
                    && status.receiver_id == receipt.receiver_id
                    && status.delivery_key == receipt.delivery_key
                    && status.binding_sha256 == receipt.binding_sha256
                    && status.scheduling.acceptance_owner_generation
                        == receipt.acceptance_owner_generation,
            )?;
            if let Some(p) = &status.summary.publication {
                binding(
                    p.parent_message_id == receipt.message.message_id
                        && p.session_id == receipt.message.session_id,
                )?;
            }
        }
        Self::Lookup {
            outcome,
            receipt_ref,
            receipt,
        } => {
            one(outcome, "found not_found")?;
            binding(
                (outcome == "found") == receipt.is_some()
                    && receipt.is_some() == receipt_ref.is_some(),
            )?;
            if let (Some(r), Some(p)) = (receipt_ref, receipt) {
                r.validate()?;
                p.validate()?;
                binding(
                    *r == typed_ref(
                        Domain::Delivery(DeliveryDomain::Receipt),
                        p.as_ref(),
                        &p.receipt_id,
                    )?,
                )?;
            }
        }
        Self::Status { outcome, status } => {
            one(outcome, "found not_found")?;
            binding((outcome == "found") == status.is_some())?;
            if let Some(s) = status {
                s.validate()?;
            }
        }
    }
    Ok(())
});
schema!(Parameters, Delivery, |self| {
    match self {
        Self::Receive(r) => r.validate(),
        Self::Selector(s) => s.validate(),
    }
});
schema!(Request, Delivery, |self| {
    yes(self.version == 1)?;
    uuid(&self.id)?;
    one(
        &self.method,
        "handoff_receive handoff_lookup handoff_status",
    )?;
    self.params.validate()?;
    binding(matches!(
        (&self.params, self.method.as_str()),
        (Parameters::Receive(_), "handoff_receive")
            | (Parameters::Selector(_), "handoff_lookup" | "handoff_status")
    ))
});
schema!(Reply, Delivery, |self| {
    yes(self.version == 1)?;
    if let Some(v) = &self.id {
        uuid(v)?;
    }
    uuid(&self.runtime_id)?;
    binding(self.result.is_some() != self.error.is_some())?;
    if let Some(r) = &self.result {
        r.validate()?;
        binding(self.id.is_some())?;
    }
    optional(&self.error)
});

schema!(Created, Delivery, |self| { uint(self.created) });
schema!(Completed, Delivery, |self| {
    uint(self.created)?;
    uint(self.completed)?;
    binding(self.completed >= self.created)
});
schema!(NativeModel, Delivery, |self| {
    id(&self.provider_id)?;
    id(&self.model_id)?;
    one(&self.variant, "default")
});
schema!(UserInfo, Delivery, |self| {
    native(&self.id, "msg_")?;
    native(&self.session_id, "ses_")?;
    one(&self.role, "user")?;
    self.time.validate()?;
    id(&self.agent)?;
    self.model.validate()
});
schema!(NativeRequestTextPart, Delivery, |self| {
    native(&self.id, "prt_")?;
    native(&self.message_id, "msg_")?;
    native(&self.session_id, "ses_")?;
    one(&self.kind, "text")?;
    yes(self.ignored)?;
    payload(&self.text, true)
});
schema!(NativeSummaryTextPart, Delivery, |self| {
    native(&self.id, "prt_")?;
    native(&self.message_id, "msg_")?;
    native(&self.session_id, "ses_")?;
    one(&self.kind, "text")?;
    payload(&self.text, false)
});
schema!(NativePath, Delivery, |self| {
    path(&self.cwd)?;
    path(&self.root)
});
schema!(Cache, Delivery, |self| {
    yes(self.read == 0 && self.write == 0)
});
schema!(Tokens, Delivery, |self| {
    uint(self.input)?;
    uint(self.output)?;
    yes(self.reasoning == 0)?;
    self.cache.validate()
});
schema!(AssistantInfo, Delivery, |self| {
    native(&self.id, "msg_")?;
    native(&self.session_id, "ses_")?;
    one(&self.role, "assistant")?;
    self.time.validate()?;
    native(&self.parent_id, "msg_")?;
    id(&self.model_id)?;
    id(&self.provider_id)?;
    one(&self.mode, "report_only_v1")?;
    id(&self.agent)?;
    self.path.validate()?;
    yes(self.cost == 0)?;
    self.tokens.validate()?;
    one(&self.variant, "default")?;
    one(&self.finish, "stop")
});
schema!(NativeRequestMessage, Delivery, |self| {
    self.info.validate()?;
    list(&self.parts, 1)?;
    yes(self.parts.len() == 1)?;
    binding(
        self.parts[0].message_id == self.info.id
            && self.parts[0].session_id == self.info.session_id,
    )
});
schema!(NativeSummaryMessage, Delivery, |self| {
    self.info.validate()?;
    list(&self.parts, 1)?;
    yes(self.parts.len() == 1)?;
    binding(
        self.parts[0].message_id == self.info.id
            && self.parts[0].session_id == self.info.session_id,
    )
});
schema!(NativeMessage, Delivery, |self| {
    match self {
        Self::Request(m) => m.validate(),
        Self::Summary(m) => m.validate(),
    }
});
