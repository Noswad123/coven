//! Private cooperating-host orchestration. No JSON-to-caller/evidence factory.
use super::*;
use super::{
    journal::{Journal, KnownOwnership},
    transport::{CallBudget, SelectedChannel},
};
use crate::{
    coordination::native as k,
    storage::{SystemEvidenceIo, WorkspaceGuard},
};
use n::wire::{ExactRef, Selector};
use std::{
    path::{Path, PathBuf},
    time::Duration,
};

pub(super) trait ReportingHost {
    /// Private selected owner/source gate; closes synchronously on any change.
    fn release_snapshot(&self, _generation: &str) -> Result<super::release::ReleaseSnapshot> {
        Err(crate::Error("owner_unavailable"))
    }
    fn now_unix_ms(&self) -> Result<u64>;
    fn authorize(&self, request: &Request, historical: bool) -> Result<()>;
    fn authorize_read(&self, intent: Option<&ExactRef>) -> Result<()>;
    fn owner_generation(&self) -> Result<String>;
    /// Local live owner/gate/profile/source selection checks only, no nested
    /// WorkspaceGuard acquisition and no receiver/native I/O.
    fn current(&self, generation: &str) -> Result<()>;
}
pub(super) struct ReportingCaller<'a> {
    root: PathBuf,
    coordination: &'a k::TrustedCoordinationCaller,
    query: Vec<u8>,
    host: Box<dyn ReportingHost>,
    identity: [u8; 32],
}
impl<'a> ReportingCaller<'a> {
    pub(super) fn provision(
        root: &Path,
        coordination: &'a k::TrustedCoordinationCaller,
        query: Vec<u8>,
        host: Box<dyn ReportingHost>,
    ) -> Result<Self> {
        Self::provision_with_budget(root, coordination, query, host, None)
    }
    pub(super) fn provision_with_budget(
        root: &Path,
        coordination: &'a k::TrustedCoordinationCaller,
        query: Vec<u8>,
        host: Box<dyn ReportingHost>,
        budget: Option<&CallBudget>,
    ) -> Result<Self> {
        check_budget(budget)?;
        // The first guarded derivation authenticates the sealed K caller and
        // selected batch. Labels and parsed progress are never accepted.
        let guard = match budget {
            Some(budget) => budget.guard(root)?,
            None => WorkspaceGuard::existing(root, Duration::from_secs(3))?,
        };
        check_budget(budget)?;
        derive_report(root, &query, coordination, &guard)?;
        check_budget(budget)?;
        use ring::rand::SecureRandom;
        let mut identity = [0; 32];
        ring::rand::SystemRandom::new()
            .fill(&mut identity)
            .map_err(|_| crate::Error("owner_unavailable"))?;
        check_budget(budget)?;
        Ok(Self {
            root: guard.root().into(),
            coordination,
            query,
            host,
            identity,
        })
    }
    fn report(&self, guard: &WorkspaceGuard) -> Result<n::wire::Report> {
        let mut query = n::parse_json(&self.query)?;
        query["now_unix_ms"] = serde_json::json!(self.host.now_unix_ms()?);
        derive_report(&self.root, &encode(&query)?, self.coordination, guard)
    }
    fn snapshot(&self, guard: &WorkspaceGuard) -> Result<(n::wire::Report, k::KReportingSnapshot)> {
        let mut query = n::parse_json(&self.query)?;
        query["now_unix_ms"] = serde_json::json!(self.host.now_unix_ms()?);
        report::derive_snapshot(&self.root, &encode(&query)?, self.coordination, guard)
    }
}

/// An owned, non-Clone, nonserializable permit. Dropping it permanently forfeits
/// dispatch; neither historical replay nor a confirmed on-disk claim reissues it.
pub(super) struct DispatchPermit {
    intent_ref: ExactRef,
    claim: ReportClaim,
    secret: [u8; 32],
    channel_identity: [u8; 32],
    caller_identity: [u8; 32],
}
impl Drop for DispatchPermit {
    fn drop(&mut self) {
        self.secret.fill(0);
    }
}
pub(super) struct VerifiedDeliveryEvidence {
    data: Evidence,
    reconciled: Option<(Request, MutationResult)>,
}
impl VerifiedDeliveryEvidence {
    pub(super) fn data(&self) -> &Evidence {
        &self.data
    }
    // Only the selected transport's source-checked issuer calls this constructor.
    pub(in crate::handoff_reporting::native) fn from_selected_source(data: Evidence) -> Self {
        Self {
            data,
            reconciled: None,
        }
    }
}

pub(super) struct NativeReporting<'a> {
    journal: Journal,
    caller: ReportingCaller<'a>,
    channel: SelectedChannel,
}
impl<'a> NativeReporting<'a> {
    #[cfg(test)]
    pub(super) fn into_controlled_store(self) -> (Journal, SelectedChannel) {
        (self.journal, self.channel)
    }
    #[cfg(test)]
    pub(super) fn from_controlled_store(
        (journal, channel): (Journal, SelectedChannel),
        caller: ReportingCaller<'a>,
    ) -> Self {
        Self {
            journal,
            caller,
            channel,
        }
    }
    pub(super) fn provision(
        ownership: KnownOwnership,
        caller: ReportingCaller<'a>,
        channel: SelectedChannel,
    ) -> Self {
        Self {
            journal: Journal::new(ownership),
            caller,
            channel,
        }
    }
    fn guard(&self) -> Result<WorkspaceGuard> {
        WorkspaceGuard::existing(&self.caller.root, Duration::from_secs(3))
    }
    fn budget_guard(&self, budget: Option<&CallBudget>) -> Result<WorkspaceGuard> {
        match budget {
            Some(budget) => budget.guard(&self.caller.root),
            None => self.guard(),
        }
    }
    pub(super) fn lookup(&self, key: &str) -> Result<Lookup> {
        self.lookup_with_budget(key, None)
    }
    pub(super) fn lookup_with_budget(
        &self,
        key: &str,
        budget: Option<&CallBudget>,
    ) -> Result<Lookup> {
        check_budget(budget)?;
        self.caller.host.authorize_read(None)?;
        check_budget(budget)?;
        let result = self.journal.lookup(key, &self.budget_guard(budget)?)?;
        check_budget(budget)?;
        Ok(result)
    }
    pub(super) fn status(&self, intent: &ExactRef) -> Result<StatusView> {
        self.status_with_budget(intent, None)
    }
    pub(super) fn status_with_budget(
        &self,
        intent: &ExactRef,
        budget: Option<&CallBudget>,
    ) -> Result<StatusView> {
        check_budget(budget)?;
        self.caller.host.authorize_read(Some(intent))?;
        check_budget(budget)?;
        let result = self.journal.status(intent, &self.budget_guard(budget)?)?;
        check_budget(budget)?;
        Ok(result)
    }
    pub(super) fn pending_request(&self, intent: &ExactRef) -> Result<Option<Request>> {
        self.pending_request_with_budget(intent, None)
    }
    pub(super) fn pending_request_with_budget(
        &self,
        intent: &ExactRef,
        budget: Option<&CallBudget>,
    ) -> Result<Option<Request>> {
        check_budget(budget)?;
        self.caller.host.authorize_read(Some(intent))?;
        check_budget(budget)?;
        let result = self
            .journal
            .pending_request(intent, &self.budget_guard(budget)?)?;
        check_budget(budget)?;
        Ok(result)
    }
    fn replay(
        &self,
        request: &Request,
        guard: &WorkspaceGuard,
        budget: Option<&CallBudget>,
    ) -> Result<Option<MutationResult>> {
        if let Some(budget) = budget {
            budget.check()?;
        }
        self.caller.host.authorize(request, true)?;
        if let Some(budget) = budget {
            budget.check()?;
        }
        let prior = self.journal.lookup(&request.request_id, guard)?;
        if prior.receipt.is_none() {
            return Ok(None);
        }
        if let Some(budget) = budget {
            budget.check()?;
        }
        let (result, fresh) = self.journal.apply_with_budget(
            request,
            None,
            None,
            guard,
            &SystemEvidenceIo,
            budget,
        )?;
        require(!fresh, "binding_mismatch")?;
        Ok(Some(result))
    }
    pub(super) fn prepare(&self, request: &Request) -> Result<MutationResult> {
        self.prepare_with_budget(request, None)
    }
    pub(super) fn prepare_with_budget(
        &self,
        request: &Request,
        budget: Option<&CallBudget>,
    ) -> Result<MutationResult> {
        check_budget(budget)?;
        require(
            matches!(request.operation, Operation::Prepare(_)),
            "schema_invalid",
        )?;
        let guard = self.budget_guard(budget)?;
        if let Some(result) = self.replay(request, &guard, budget)? {
            check_budget(budget)?;
            return Ok(result);
        }
        self.caller.host.authorize(request, false)?;
        check_budget(budget)?;
        let Operation::Prepare(p) = &request.operation else {
            unreachable!()
        };
        require(self.caller.report(&guard)? == p.report, "source_blocked")?;
        check_budget(budget)?;
        self.channel.preflight_receive(&p.receive)?;
        check_budget(budget)?;
        let intent = Intent {
            report: p.report.clone(),
            receive: p.receive.clone(),
            binding_sha256: n_hash(n::DeliveryDomain::Binding, &p.receive)?,
            state: State::Prepared,
            claim: None,
            evidence_refs: vec![],
        };
        let result = self
            .journal
            .apply_with_budget(
                request,
                Some(intent),
                None,
                &guard,
                &SystemEvidenceIo,
                budget,
            )?
            .0;
        check_budget(budget)?;
        Ok(result)
    }
    pub(super) fn claim(
        &self,
        request: &Request,
    ) -> Result<(MutationResult, Option<DispatchPermit>)> {
        self.claim_with_budget(request, None)
    }
    pub(super) fn claim_with_budget(
        &self,
        request: &Request,
        budget: Option<&CallBudget>,
    ) -> Result<(MutationResult, Option<DispatchPermit>)> {
        self.claim_with_budget_io(request, budget, &SystemEvidenceIo)
    }
    pub(super) fn claim_with_budget_io(
        &self,
        request: &Request,
        budget: Option<&CallBudget>,
        io: &impl crate::storage::EvidenceIo,
    ) -> Result<(MutationResult, Option<DispatchPermit>)> {
        check_budget(budget)?;
        let Operation::Claim(selector) = &request.operation else {
            return Err(crate::Error("schema_invalid"));
        };
        let guard = self.budget_guard(budget)?;
        if let Some(result) = self.replay(request, &guard, budget)? {
            check_budget(budget)?;
            return Ok((result, None));
        }
        self.caller.host.authorize(request, false)?;
        check_budget(budget)?;
        let generation = self.caller.host.owner_generation()?;
        check_budget(budget)?;
        schema::id(&generation)?;
        self.caller.host.current(&generation)?;
        check_budget(budget)?;
        let mut intent = self.journal.status(&selector.intent_ref, &guard)?.intent;
        check_budget(budget)?;
        require(
            self.caller.report(&guard)? == intent.report,
            "source_blocked",
        )?;
        check_budget(budget)?;
        self.channel.preflight_receive(&intent.receive)?;
        check_budget(budget)?;
        let mut secret = [0; 32];
        use ring::rand::SecureRandom;
        ring::rand::SystemRandom::new()
            .fill(&mut secret)
            .map_err(|_| crate::Error("owner_unavailable"))?;
        let claim = ReportClaim {
            intent_ref: selector.intent_ref.clone(),
            owner_generation: generation,
            secret_sha256: n::raw_sha256(&secret),
        };
        intent.state = State::Claimed;
        intent.claim = Some(claim.clone());
        let published =
            self.journal
                .apply_with_budget(request, Some(intent), None, &guard, io, budget);
        // Publication can commit the claim before the shared deadline expires.
        // Withhold its live secret permanently; exact-key recovery is data only.
        let checked = check_budget(budget);
        if published.is_err() || checked.is_err() {
            secret.fill(0);
        }
        let (result, fresh) = published?;
        checked?;
        let permit = if fresh {
            Some(DispatchPermit {
                intent_ref: selector.intent_ref.clone(),
                claim,
                secret,
                channel_identity: self.channel.identity(),
                caller_identity: self.caller.identity,
            })
        } else {
            secret.fill(0);
            None
        };
        Ok((result, permit))
    }
    /// The permit is moved, even if a gate fails. Connecting and all socket I/O
    /// occur outside the guard; the final short guarded callback only rechecks
    /// local authority/K facts and consumes the secret before the first write.
    pub(super) fn dispatch(
        &self,
        permit: DispatchPermit,
        correlation: String,
        selector: &Selector,
        budget: &CallBudget,
    ) -> Result<n::wire::Reply> {
        require(
            permit.channel_identity == self.channel.identity()
                && permit.caller_identity == self.caller.identity,
            "owner_unavailable",
        )?;
        budget.check()?;
        self.caller.host.authorize_read(Some(&permit.intent_ref))?;
        let intent = self
            .journal
            .status(&permit.intent_ref, &budget.guard(&self.caller.root)?)?
            .intent;
        let request = n::wire::Request {
            version: 1,
            id: correlation,
            method: "handoff_receive".into(),
            params: n::wire::Parameters::Receive(Box::new(intent.receive.clone())),
        };
        let claim_ref = reference(Domain::Claim, &permit.claim)?;
        let intent_ref = permit.intent_ref.clone();
        let result = self
            .channel
            .receive(&request, budget, permit, |permit, channel_gate| {
                self.caller.host.current(&permit.claim.owner_generation)?;
                require(
                    self.caller.host.owner_generation()? == permit.claim.owner_generation,
                    "owner_unavailable",
                )?;
                let owner = self
                    .caller
                    .host
                    .release_snapshot(&permit.claim.owner_generation)?;
                let channel = channel_gate()?;
                let guard = budget.guard(&self.caller.root)?;
                let current = self.journal.status(&permit.intent_ref, &guard)?.intent;
                require(
                    current.state == State::Claimed
                        && current.claim.as_ref() == Some(&permit.claim)
                        && n::raw_sha256(&permit.secret) == permit.claim.secret_sha256,
                    "owner_unavailable",
                )?;
                // All readiness callbacks precede this last actual K projection.
                // Afterwards only captured latch/clock checks may run.
                let (report, material) = self.caller.snapshot(&guard)?;
                require(report == current.report, "source_blocked")?;
                owner.check()?;
                budget.check()?;
                let final_now = channel.check(&self.channel, &current.receive)?;
                require(material.valid_at(final_now), "source_blocked")?;
                Ok(())
            });
        // Cancellation/deadline leaves the durable claim fence intact. Never
        // acquire independent settlement locks after a preempted exchange.
        budget.check()?;
        let verified = result.as_ref().ok().and_then(|reply| {
            self.channel
                .verify_received(&intent, selector, reply, budget)
                .ok()
        });
        let state = if verified.is_some() {
            RecordState::Received
        } else if result.as_ref().is_ok_and(|reply| {
            reply
                .error
                .as_ref()
                .is_some_and(|e| e.delivery == "rejected")
        }) {
            RecordState::Rejected
        } else if result
            .as_ref()
            .is_err_and(|e| matches!(e.code(), "source_blocked" | "owner_unavailable"))
        {
            RecordState::Withheld
        } else {
            RecordState::Unknown
        };
        budget.check()?;
        let guard = budget.guard(&self.caller.root)?;
        let (revision, time) = self.journal.head(&guard)?;
        let record = Request {
            contract: CONTRACT.into(),
            authority_id: intent.receive.sender.controller_authority_id.clone(),
            request_id: format!("dispatch-{}", claim_ref.sha256),
            expected_revision: revision,
            at_unix_ms: self.caller.host.now_unix_ms()?.max(time),
            operation: Operation::Record(RecordOutcome {
                intent_ref,
                evidence_ref: verified
                    .as_ref()
                    .map(|e| reference(Domain::Evidence, e.data()))
                    .transpose()?,
                state,
            }),
        };
        let recorded = self.record_with_guard(&record, verified.as_ref(), &guard, budget)?;
        budget.check()?;
        require(
            recorded.durability == Durability::Committed,
            "storage_uncertain",
        )?;
        require(
            recorded.receipt.outcome == Outcome::Recorded,
            "native_reporting_unknown",
        )?;
        if result.as_ref().is_ok_and(|reply| reply.result.is_some()) && verified.is_none() {
            return Err(crate::Error("native_reporting_unknown"));
        }
        result
    }
    pub(super) fn record(
        &self,
        request: &Request,
        verified: Option<&VerifiedDeliveryEvidence>,
        budget: &CallBudget,
    ) -> Result<MutationResult> {
        budget.check()?;
        let guard = budget.guard(&self.caller.root)?;
        let result = self.record_with_guard(request, verified, &guard, budget)?;
        budget.check()?;
        Ok(result)
    }
    fn record_with_guard(
        &self,
        request: &Request,
        verified: Option<&VerifiedDeliveryEvidence>,
        guard: &WorkspaceGuard,
        budget: &CallBudget,
    ) -> Result<MutationResult> {
        budget.check()?;
        let Operation::Record(p) = &request.operation else {
            return Err(crate::Error("schema_invalid"));
        };
        if let Some(result) = self.replay(request, guard, Some(budget))? {
            return Ok(result);
        }
        self.caller.host.authorize(request, true)?;
        budget.check()?;
        // Reconcile already published this selected-source proof causally. The
        // controller's explicit Record continuation is data-only, not a new fact.
        if let Some((original, result)) = verified.and_then(|e| e.reconciled.as_ref()) {
            schema::request(request)?;
            let Operation::Reconcile(selected) = &original.operation else {
                return Err(crate::Error("binding_mismatch"));
            };
            let retained = self.journal.lookup(&original.request_id, guard)?;
            require(
                p.intent_ref == selected.intent_ref
                    && request.authority_id == original.authority_id
                    && p.state == RecordState::Received
                    && p.evidence_ref
                        == verified
                            .map(|e| reference(Domain::Evidence, e.data()))
                            .transpose()?
                    && retained.publication == Publication::Confirmed
                    && retained.receipt.as_ref() == Some(&result.receipt),
                "binding_mismatch",
            )?;
            return Ok(result.clone());
        }
        let mut intent = self.journal.status(&p.intent_ref, guard)?.intent;
        intent.state = match p.state {
            RecordState::Withheld => State::Withheld,
            RecordState::Rejected => State::Rejected,
            RecordState::Unknown => State::Unknown,
            RecordState::Received => State::Received,
        };
        let evidence = verified.map(|e| &e.data);
        require(
            (p.state == RecordState::Received) == evidence.is_some(),
            "unauthorized",
        )?;
        if let Some(e) = evidence {
            let r = reference(Domain::Evidence, e)?;
            require(p.evidence_ref == Some(r.clone()), "binding_mismatch")?;
            if !intent.evidence_refs.contains(&r) {
                intent.evidence_refs.push(r);
                intent.evidence_refs.sort();
            }
        }
        budget.check()?;
        Ok(self
            .journal
            .apply_with_budget(
                request,
                Some(intent),
                evidence,
                guard,
                &SystemEvidenceIo,
                Some(budget),
            )?
            .0)
    }
    /// Explicit N reads only. A new reconcile never settles a pending stage;
    /// exact retained original request data must be resubmitted separately first.
    pub(super) fn reconcile(
        &self,
        request: &Request,
        selector: &Selector,
        lookup_id: String,
        status_id: String,
        budget: &CallBudget,
    ) -> Result<Option<VerifiedDeliveryEvidence>> {
        self.reconcile_with_io(
            request,
            selector,
            lookup_id,
            status_id,
            budget,
            &SystemEvidenceIo,
        )
    }
    pub(super) fn reconcile_with_io(
        &self,
        request: &Request,
        selector: &Selector,
        lookup_id: String,
        status_id: String,
        budget: &CallBudget,
        io: &impl crate::storage::EvidenceIo,
    ) -> Result<Option<VerifiedDeliveryEvidence>> {
        budget.check()?;
        let Operation::Reconcile(_) = &request.operation else {
            return Err(crate::Error("schema_invalid"));
        };
        self.caller.host.authorize(request, true)?;
        budget.check()?;
        let snapshot = {
            let guard = budget.guard(&self.caller.root)?;
            if self.replay(request, &guard, Some(budget))?.is_some() {
                budget.check()?;
                return Ok(None);
            }
            self.journal.reconcile_snapshot(request, &guard)?
        };
        let intent = &snapshot.intent;
        require(
            selector.delivery_key == intent.receive.delivery_key
                && selector.expected_binding_sha256 == intent.binding_sha256
                && selector.receiver_id == intent.receive.destination.receiver_id,
            "binding_mismatch",
        )?;
        let mut verified = self
            .channel
            .read_evidence(intent, selector, lookup_id, status_id, budget)?;
        budget.check()?;
        let guard = budget.guard(&self.caller.root)?;
        self.caller.host.authorize(request, true)?;
        budget.check()?;
        let result = self.journal.reconcile_commit(
            request,
            snapshot,
            verified.as_ref(),
            &guard,
            io,
            budget,
        )?;
        budget.check()?;
        require(
            result.durability == Durability::Committed,
            "storage_uncertain",
        )?;
        require(
            result.receipt.outcome == Outcome::Recorded,
            "native_reporting_unknown",
        )?;
        if let Some(evidence) = &mut verified {
            evidence.reconciled = Some((request.clone(), result));
        }
        Ok(verified)
    }
}

fn check_budget(budget: Option<&CallBudget>) -> Result<()> {
    budget.map_or(Ok(()), CallBudget::check)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn live_permit_and_verified_evidence_are_not_clone_or_serializable_data() {
        trait NotData<A> {
            fn prove() {}
        }
        struct IfClone;
        struct IfSerialize;
        struct IfDeserialize;
        impl<T: ?Sized> NotData<()> for T {}
        impl<T: ?Sized + Clone> NotData<IfClone> for T {}
        impl<T: ?Sized + serde::Serialize> NotData<IfSerialize> for T {}
        impl<T: serde::de::DeserializeOwned> NotData<IfDeserialize> for T {}
        // Adding any forbidden implementation makes type inference ambiguous.
        let _ = <DispatchPermit as NotData<_>>::prove;
        let _ = <VerifiedDeliveryEvidence as NotData<_>>::prove;
        let _ = <k::KReportingSnapshot as NotData<_>>::prove;
    }
}
