use super::*;
use crate::{
    coordination::codec,
    storage::{self, Delivery, EvidenceIo},
};
use std::{fmt, path::PathBuf};

pub enum AdapterOutcome {
    UnsupportedManual,
    Rejected,
    Unknown,
    Fixture(Box<FixtureReceipt>),
}
pub trait Adapter {
    fn deliver(&mut self, binding: &DeliveryBinding) -> AdapterOutcome;
}
pub struct ManualAdapter;
impl Adapter for ManualAdapter {
    fn deliver(&mut self, _: &DeliveryBinding) -> AdapterOutcome {
        AdapterOutcome::UnsupportedManual
    }
}

/// Private, non-Clone, non-serializable one-shot capability. Disk holds only a digest.
pub struct DispatchPermit {
    root: PathBuf,
    authority: String,
    intent_ref: ExactRef,
    claim_ref: ExactRef,
    secret: String,
}
impl fmt::Debug for DispatchPermit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("DispatchPermit(<opaque>)")
    }
}
impl Controller<'_> {
    pub fn claim_dispatch(&self, raw: &[u8]) -> Result<ClaimReport> {
        self.claim_with(raw, &storage::SystemEvidenceIo)
    }
    fn claim_with(&self, raw: &[u8], io: &impl EvidenceIo) -> Result<ClaimReport> {
        let q = schema::intent_selector(raw)?;
        self.caller.authorize("claim_dispatch", &q)?;
        let root = read_fs::workspace(self.root)?;
        let guard = WorkspaceGuard::existing(&root, WAIT)?;
        let mut h = store::load(&root, &guard, schema::text(&q["authority_id"])?)?;
        let intent_ref: ExactRef = serde_json::from_value(q["intent_ref"].clone())?;
        let i = h
            .intents
            .get(&intent_ref)
            .ok_or(crate::Error("reporting_intent_unknown"))?;
        require(i.claim_ref.is_none(), "reporting_already_claimed")?;
        let now = schema::uint(&q["now_unix_ms"])?;
        h.check_clock(now)?;
        let report = h.report(&i.binding.report_ref)?;
        let current = projection::derive(self, &root, &guard, &h, &i.binding.batch_ref, now)?;
        require(
            current.basis_sha256 == report.basis_sha256 && projection::eligible(&current.report),
            "reporting_dispatch_ineligible",
        )?;
        let again = projection::derive(self, &root, &guard, &h, &i.binding.batch_ref, now)?;
        require(current == again, "reporting_external_drift")?;
        let secret = crate::platform::random_uuid_hex()?;
        let entry = store::Entry::Claim {
            intent_ref: intent_ref.clone(),
            secret_sha256: codec::bytes_hash(secret.as_bytes()),
        };
        let claim_ref = schema::reference("frame", &entry)?;
        let durability = h.append(&guard, entry, now, io)?;
        // Confirm the newly linked claim before allowing any adapter invocation.
        let confirmed =
            durability == Delivery::Committed && h.confirm(&guard, io)? == Delivery::Committed;
        let permit = confirmed.then(|| DispatchPermit {
            root,
            authority: h.authority.clone(),
            intent_ref,
            claim_ref: claim_ref.clone(),
            secret,
        });
        Ok(ClaimReport {
            publication: ServiceReport {
                record_ref: claim_ref,
                durability: if confirmed {
                    Delivery::Committed
                } else {
                    Delivery::DurabilityUncertain
                },
            },
            permit,
        })
    }

    /// Consumes the one-shot permit, invokes an adapter outside the lock, then records.
    pub fn record_delivery(
        &self,
        permit: DispatchPermit,
        adapter: &mut impl Adapter,
        receiver: &dyn FixtureReceiver,
        now: u64,
    ) -> Result<ServiceReport> {
        self.record_with(permit, adapter, receiver, now, &storage::SystemEvidenceIo)
    }
    fn record_with(
        &self,
        permit: DispatchPermit,
        adapter: &mut impl Adapter,
        receiver: &dyn FixtureReceiver,
        now: u64,
        io: &impl EvidenceIo,
    ) -> Result<ServiceReport> {
        let root = read_fs::workspace(self.root)?;
        require(root == permit.root, "reporting_permit_workspace")?;
        self.caller.authorize("record_delivery",&json!({"authority_id":permit.authority,"intent_ref":permit.intent_ref,"now_unix_ms":now}))?;
        let binding = {
            let guard = WorkspaceGuard::existing(&root, WAIT)?;
            let h = store::load(&root, &guard, &permit.authority)?;
            h.check_clock(now)?;
            let i = h
                .intents
                .get(&permit.intent_ref)
                .ok_or(crate::Error("reporting_intent_unknown"))?;
            require(
                i.claim_ref.as_ref() == Some(&permit.claim_ref)
                    && i.secret_sha256.as_deref()
                        == Some(codec::bytes_hash(permit.secret.as_bytes()).as_str())
                    && i.outcome.is_none(),
                "reporting_permit_invalid_or_spent",
            )?;
            require(
                h.confirm(&guard, io)? == Delivery::Committed,
                "reporting_claim_durability_unknown",
            )?;
            i.binding.clone()
        };
        let outcome = match adapter.deliver(&binding) {
            AdapterOutcome::UnsupportedManual => Outcome {
                state: DeliveryState::UnsupportedManual,
                receipt: None,
                artifacts: Vec::new(),
            },
            AdapterOutcome::Rejected => Outcome {
                state: DeliveryState::Rejected,
                receipt: None,
                artifacts: Vec::new(),
            },
            AdapterOutcome::Unknown => unknown(),
            AdapterOutcome::Fixture(receipt) => self
                .verified_outcome(&binding, Some(*receipt), receiver)
                .unwrap_or_else(|_| unknown()),
        };
        let guard = WorkspaceGuard::existing(&root, WAIT)?;
        let mut h = store::load(&root, &guard, &permit.authority)?;
        // Concurrent reconciliation may already have established facts; never overwrite.
        require(
            h.intents[&permit.intent_ref].outcome.is_none(),
            "reporting_outcome_already_recorded",
        )?;
        let entry = store::Entry::Outcome {
            intent_ref: permit.intent_ref,
            claim_ref: permit.claim_ref,
            outcome,
        };
        h.publish_outcome(&guard, entry, now, io)
    }
    fn verified_outcome(
        &self,
        binding: &DeliveryBinding,
        expected: Option<FixtureReceipt>,
        receiver: &dyn FixtureReceiver,
    ) -> Result<Outcome> {
        let receipt = receiver
            .lookup(binding)?
            .ok_or(crate::Error("reporting_fixture_receipt_missing"))?;
        schema::receipt(&receipt, binding)?;
        require(
            expected.as_ref().is_none_or(|e| e == &receipt),
            "reporting_fixture_receipt_mismatch",
        )?;
        let mut artifacts = Vec::new();
        if let Some(reference) = &receipt.user_summary_ref {
            let (first, a) = projection::resolve(self, reference)?;
            let second = projection::resolve(self, reference)?;
            require((first, a.clone()) == second, "reporting_external_drift")?;
            if let Some(a) = a {
                artifacts.push(a);
            }
        }
        Ok(Outcome {
            state: DeliveryState::Delivered,
            receipt: Some(receipt),
            artifacts,
        })
    }
    pub fn reconcile_delivery(
        &self,
        raw: &[u8],
        receiver: &dyn FixtureReceiver,
    ) -> Result<ServiceReport> {
        let q = schema::intent_selector(raw)?;
        self.caller.authorize("reconcile_delivery", &q)?;
        let root = read_fs::workspace(self.root)?;
        // Receiver lookup is outside the workspace lock; no adapter send occurs.
        let (binding, claim_ref) = {
            let guard = WorkspaceGuard::existing(&root, WAIT)?;
            let h = store::load(&root, &guard, schema::text(&q["authority_id"])?)?;
            let r: ExactRef = serde_json::from_value(q["intent_ref"].clone())?;
            let i = h
                .intents
                .get(&r)
                .ok_or(crate::Error("reporting_intent_unknown"))?;
            (
                i.binding.clone(),
                i.claim_ref
                    .clone()
                    .ok_or(crate::Error("reporting_not_claimed"))?,
            )
        };
        let outcome = self.verified_outcome(&binding, None, receiver)?;
        let guard = WorkspaceGuard::existing(&root, WAIT)?;
        let mut h = store::load(&root, &guard, schema::text(&q["authority_id"])?)?;
        let entry = store::Entry::Outcome {
            intent_ref: serde_json::from_value(q["intent_ref"].clone())?,
            claim_ref,
            outcome,
        };
        h.publish_outcome(
            &guard,
            entry,
            schema::uint(&q["now_unix_ms"])?,
            &storage::SystemEvidenceIo,
        )
    }
}
fn unknown() -> Outcome {
    Outcome {
        state: DeliveryState::Unknown,
        receipt: None,
        artifacts: Vec::new(),
    }
}

#[cfg(test)]
pub(super) mod test_access {
    use super::*;
    pub(in crate::handoff_reporting) fn claim(
        c: &Controller<'_>,
        raw: &[u8],
        io: &impl EvidenceIo,
    ) -> Result<ClaimReport> {
        c.claim_with(raw, io)
    }
    pub(in crate::handoff_reporting) fn record(
        c: &Controller<'_>,
        permit: DispatchPermit,
        a: &mut impl Adapter,
        r: &dyn FixtureReceiver,
        now: u64,
        io: &impl EvidenceIo,
    ) -> Result<ServiceReport> {
        c.record_with(permit, a, r, now, io)
    }
}
