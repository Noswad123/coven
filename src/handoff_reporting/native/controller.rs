//! Controller-only opaque access to the actual journal and selected transport.
//! Dispatch permits and verified delivery evidence never leave J.
use super::{service::NativeReporting, transport::CallBudget, *};
use n::wire::{ExactRef, Selector};
use std::{
    sync::{Arc, atomic::AtomicBool},
    time::Instant,
};

pub(crate) struct ControllerReporting<'a> {
    service: NativeReporting<'a>,
}

impl<'a> ControllerReporting<'a> {
    pub(super) fn provision(service: NativeReporting<'a>) -> Self {
        Self { service }
    }

    pub(crate) fn lookup(
        &self,
        key: &str,
        deadline: Instant,
        stopped: Arc<AtomicBool>,
    ) -> Result<Lookup> {
        let budget = CallBudget::new(deadline, stopped)?;
        self.service.lookup_with_budget(key, Some(&budget))
    }

    pub(crate) fn status(
        &self,
        intent: &ExactRef,
        deadline: Instant,
        stopped: Arc<AtomicBool>,
    ) -> Result<StatusView> {
        let budget = CallBudget::new(deadline, stopped)?;
        self.service.status_with_budget(intent, Some(&budget))
    }

    /// Recovery exposes the exact original request, not a dispatch permit.
    pub(crate) fn pending_request(
        &self,
        intent: &ExactRef,
        deadline: Instant,
        stopped: Arc<AtomicBool>,
    ) -> Result<Option<Request>> {
        let budget = CallBudget::new(deadline, stopped)?;
        self.service
            .pending_request_with_budget(intent, Some(&budget))
    }

    pub(crate) fn prepare(
        &self,
        request: &Request,
        deadline: Instant,
        stopped: Arc<AtomicBool>,
    ) -> Result<MutationResult> {
        let budget = CallBudget::new(deadline, stopped)?;
        self.service.prepare_with_budget(request, Some(&budget))
    }

    /// One shared budget covers claim, confirmation, dispatch, and settlement.
    /// Historical or explicitly confirmed claims return data without sending.
    pub(crate) fn claim_and_dispatch(
        &self,
        request: &Request,
        correlation: String,
        selector: &Selector,
        deadline: Instant,
        stopped: Arc<AtomicBool>,
    ) -> Result<(MutationResult, Option<n::wire::Reply>)> {
        let budget = CallBudget::new(deadline, stopped)?;
        let (result, permit) = self.service.claim_with_budget(request, Some(&budget))?;
        let reply = permit
            .map(|permit| {
                self.service
                    .dispatch(permit, correlation, selector, &budget)
            })
            .transpose()?;
        Ok((result, reply))
    }

    /// Read-only native reconciliation followed by explicit local evidence
    /// recording. Neither recovery nor record can issue a dispatch permit.
    pub(crate) fn reconcile(
        &self,
        request: &Request,
        mut record: Request,
        selector: &Selector,
        correlations: [String; 2],
        deadline: Instant,
        stopped: Arc<AtomicBool>,
    ) -> Result<Option<MutationResult>> {
        let budget = CallBudget::new(deadline, stopped)?;
        let Operation::Reconcile(selected) = &request.operation else {
            return Err(crate::Error("schema_invalid"));
        };
        let Operation::Record(outcome) = &mut record.operation else {
            return Err(crate::Error("schema_invalid"));
        };
        require(
            outcome.intent_ref == selected.intent_ref,
            "binding_mismatch",
        )?;
        let [lookup, status] = correlations;
        let evidence = self
            .service
            .reconcile(request, selector, lookup, status, &budget)?;
        let Some(evidence) = evidence else {
            return Ok(None);
        };
        outcome.state = RecordState::Received;
        outcome.evidence_ref = Some(reference(Domain::Evidence, evidence.data())?);
        self.service
            .record(&record, Some(&evidence), &budget)
            .map(Some)
    }
}

#[cfg(test)]
mod tests;
