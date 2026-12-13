//! Closed original scope + complete current K/T metadata. No native invocation,
//! no execution-approval renewal, and no reconstruction of resource custody.
use super::{
    budget::{ControlUnit, SharedStop},
    fence_store::{FenceBinding, FenceStore},
    resource_join::ClosedOwnedScope,
    types::*,
    *,
};
use crate::{
    coordination::native::{self as k, NativeSettlementProof, SettlementClaim},
    storage::WorkspaceGuard,
};
use std::{
    fs::File,
    time::{Duration, Instant},
};
pub(super) struct SettledScope<'a> {
    domain: String,
    slot: usize,
    fence: FenceBinding,
    closed: ClosedOwnedScope,
    _batch: File,
    guard: WorkspaceGuard,
    unit: ControlUnit,
    engine: k::NativeCoordination,
    native: NativeSettlementProof,
    reads: crate::read_fs::observed::Observation,
    journal_root: std::path::PathBuf,
    journal: &'a super::journal::Journal,
}
pub(super) fn prepare<'a>(
    journal: &'a super::journal::Journal,
    source: &dyn super::dispatcher::SettlementSource,
    closed: ClosedOwnedScope,
    domain: &str,
    slot: usize,
    fence: &FenceBinding,
) -> std::result::Result<SettledScope<'a>, (crate::Error, Box<ClosedOwnedScope>)> {
    let result = (|| -> Result<_> {
        require(
            closed.matches(domain, slot, fence.generation, &fence.selection)
                && journal.root() == fence.root,
            "dispatcher_settlement_scope",
        )?;
        let unit = ControlUnit::new(Instant::now() + Duration::from_secs(3), SharedStop::new())?;
        let batch = journal.batch_lock()?;
        let guard = unit.guard(journal.root())?;
        let capture = crate::read_fs::observed::Capture::begin_settlement(
            unit.deadline(),
            unit.stop().flag(),
        )?;
        guard.observe_lock()?;
        crate::read_fs::observed::metadata(
            &journal.root().join(DIRECTORY).join(".batch.lock"),
            &batch.metadata()?,
        )?;
        let history = journal.load_with_unit(&guard, &unit)?;
        history.complete_for_settlement()?;
        let start = history
            .entries
            .values()
            .filter(|e| e.confirmed)
            .filter_map(|e| e.stage.record.as_ref())
            .find(|r| {
                r.claim.as_ref().is_some_and(|c| {
                    c.kind == ClaimKind::Start
                        && reference(Domain::Claim, c).ok().as_ref() == Some(closed.start())
                })
            })
            .ok_or(crate::Error("dispatcher_start_not_confirmed"))?;
        require(
            start.checkpoint.handle_ref.as_ref() == Some(closed.handle()),
            "dispatcher_settlement_handle",
        )?;
        if !closed.never_released() {
            require(
                history
                    .entries
                    .values()
                    .filter(|e| e.confirmed)
                    .filter_map(|e| e.stage.record.as_ref())
                    .any(|r| {
                        r.owner.as_ref().is_some_and(|o| {
                            reference(Domain::Owner, o).ok().as_ref() == closed.owner().as_ref()
                        })
                    }),
                "dispatcher_owner_not_confirmed",
            )?;
        }
        let mut callers = Vec::new();
        for plan in journal.selected_plan_bounds() {
            for role in &plan.roles {
                if !callers.contains(&role.caller) {
                    callers.push(role.caller.clone());
                }
            }
        }
        let mut claims = Vec::new();
        for entry in history.entries.values() {
            let Some(record) = &entry.stage.record else {
                continue;
            };
            let Some(claim) = &record.claim else {
                continue;
            };
            if claim.kind == ClaimKind::Start {
                continue;
            }
            require(
                !closed.never_released(),
                "dispatcher_never_released_has_native_claim",
            )?;
            let caller = claim
                .caller
                .as_ref()
                .ok_or(crate::Error("dispatcher_claim_caller"))?;
            require(
                claim.handle_ref == *closed.handle() && callers.contains(caller),
                "dispatcher_uncovered_claim",
            )?;
            let operation = match claim.kind {
                ClaimKind::Reserve => NativeOperation::Reserve,
                ClaimKind::Admit => NativeOperation::Admit,
                ClaimKind::Cancel => NativeOperation::Cancel,
                ClaimKind::Start => unreachable!(),
            };
            let role = record
                .checkpoint
                .roles
                .iter()
                .find(|r| &r.caller == caller)
                .ok_or(crate::Error("dispatcher_claim_role"))?;
            let op = match operation {
                NativeOperation::Reserve => role.operations.reserve.as_ref(),
                NativeOperation::Admit => role.operations.admit.as_ref(),
                NativeOperation::Cancel => role.operations.cancel.as_ref(),
            }
            .ok_or(crate::Error("dispatcher_claim_preparation"))?;
            require(
                op.operation == operation
                    && op.request_ref == claim.request_ref
                    && op.request_id == claim.request_ref.id
                    && op.request_sha256 == claim.request_sha256
                    && op.claim_ref.as_ref() == Some(&reference(Domain::Claim, claim)?)
                    && claim.assignment_revision == Some(role.assignment_revision),
                "dispatcher_claim_binding",
            )?;
            claims.push(SettlementClaim {
                caller: caller.clone(),
                assignment_revision: role.assignment_revision,
                operation: match operation {
                    NativeOperation::Reserve => k::types::PilotOperation::Reserve,
                    NativeOperation::Admit => k::types::PilotOperation::Admit,
                    NativeOperation::Cancel => k::types::PilotOperation::Cancel,
                },
                key: op.request_id.clone(),
                digest: op.request_sha256.clone(),
                prepared: op.prepared_ref.clone(),
                receipt: op.receipt_ref.clone(),
            });
        }
        let engine = source.restore(&guard, &unit)?;
        engine.caller().controller_queue_scope(
            &guard,
            &fence.workspace,
            &journal.selected_plan_bounds()[0].coordination_authority_id,
        )?;
        let budget = k::EffectBudget::new(unit.deadline(), unit.stop().flag())?;
        let native = engine
            .closed_scope_settlement(&callers, &claims, &guard, &budget)
            .map_err(|_| crate::Error("dispatcher_native_unknown"))?;
        // Fixed final callback phase, not a reload-until-stable loop. Linked T
        // history is validated after K settlement too; the outer capture still
        // retains the exact earlier T/K/witness reads, so a callback cannot adopt
        // a replacement snapshot. Only callback-free checks follow this load.
        journal
            .load_with_unit(&guard, &unit)?
            .complete_for_settlement()?;
        // All authorization, independent inventory and linked-history callbacks
        // are now finished. Do not reload T or invoke those callbacks again.
        let reads = capture.finish()?;
        reads.check()?;
        unit.check()?;
        Ok((batch, guard, unit, engine, native, reads))
    })();
    match result {
        Ok((batch, guard, unit, engine, native, reads)) => Ok(SettledScope {
            domain: domain.into(),
            slot,
            fence: fence.clone(),
            closed,
            _batch: batch,
            guard,
            unit,
            engine,
            native,
            reads,
            journal_root: journal.root().into(),
            journal,
        }),
        Err(error) => Err((error, Box::new(closed))),
    }
}
impl SettledScope<'_> {
    pub(super) fn into_closed(self) -> Box<ClosedOwnedScope> {
        Box::new(self.closed)
    }
    pub(super) fn read_unit(&self) -> &ControlUnit {
        &self.unit
    }
    pub(super) fn check_current(&self) -> Result<()> {
        self.unit.check()?;
        self.guard.validate_for(&self.journal_root)?;
        self.engine
            .validate_closed_scope_settlement(
                &self.native,
                &self.guard,
                &k::EffectBudget::new(self.unit.deadline(), self.unit.stop().flag())?,
            )
            .map_err(|_| crate::Error("dispatcher_native_history_changed"))?;
        self.reads.check()?;
        self.unit.check()?;
        self.native.check_domain()
    }
    pub(super) fn validate_for(&self, store: &FenceStore) -> Result<usize> {
        require(
            self.slot < 2
                && store.domain() == self.domain
                && store.slots()[self.slot].as_ref() == Some(&self.fence)
                && self.closed.matches(
                    store.domain(),
                    self.slot,
                    self.fence.generation,
                    &self.fence.selection,
                )
                && self.guard.root() == self.journal_root,
            "dispatcher_stale_settlement",
        )?;
        self.check_current()?;
        Ok(self.slot)
    }
}
