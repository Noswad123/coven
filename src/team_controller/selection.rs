//! Selected lineage is authority only for this private selection boundary, not
//! K predecessor proof, a live owner, or permission to change a T checkpoint.
use super::publication::OwnershipLogIo;
use super::*;
use crate::{
    coordination::native::{self as k, EffectBudget},
    storage::WorkspaceGuard,
};
use n::wire::Caller;

/// Independently selected read authority. A catalog hash never supplies this
/// source, and historical verification never reconstructs a live controller.
pub(crate) trait LinkedHistorySource {
    /// Scope proof use inside the source's qualified read window. Legacy sources
    /// retain their original acquisition behavior through this default adapter.
    fn with_history(
        &self,
        edge: &SelectedPlanLineage,
        guard: &WorkspaceGuard,
        unit: &super::budget::ControlUnit,
        consume: &mut dyn FnMut(&k::LinkedSelectionProof) -> Result<()>,
    ) -> Result<()> {
        let proof = self.history(edge, guard, unit)?;
        consume(&proof)
    }
    fn with_history_settlement(
        &self,
        edge: &SelectedPlanLineage,
        guard: &WorkspaceGuard,
        unit: &super::budget::ControlUnit,
        consume: &mut dyn FnMut(&k::LinkedSelectionProof) -> Result<()>,
    ) -> Result<()> {
        let proof = self.history_settlement(edge, guard, unit)?;
        consume(&proof)
    }
    fn history_settlement(
        &self,
        _edge: &SelectedPlanLineage,
        _guard: &WorkspaceGuard,
        _unit: &super::budget::ControlUnit,
    ) -> Result<k::LinkedSelectionProof> {
        Err(crate::Error(
            "team_controller_settlement_history_unqualified",
        ))
    }
    /// The supplied WS guard is already held: local K metadata only, no nested
    /// guard acquisition or profile/native reader I/O.
    fn history(
        &self,
        edge: &SelectedPlanLineage,
        guard: &WorkspaceGuard,
        unit: &super::budget::ControlUnit,
    ) -> Result<k::LinkedSelectionProof>;
}

#[derive(Serialize)]
pub(crate) struct PlanEdge {
    old_plan_ref: ExactRef,
    new_plan_ref: ExactRef,
    // Full immutable pins bind workspace, both authorities, run, external owner,
    // selection authority, batch/vector, profile/report, Limits and every Role.
    old: Plan,
    new: Plan,
    predecessor: Caller,
    replacement: Caller,
}
impl PlanEdge {
    pub(super) fn plans(&self) -> (&Plan, &Plan) {
        (&self.old, &self.new)
    }

    pub(super) fn callers(&self) -> (&Caller, &Caller) {
        (&self.predecessor, &self.replacement)
    }
}

pub(super) trait TrustedSelectionHost {
    fn approve(&self, _edge: &PlanEdge) -> bool {
        false
    }
}

pub(crate) struct SelectedPlanLineage {
    edge: PlanEdge,
    commitment: String,
}

impl SelectedPlanLineage {
    pub(super) fn refs(&self) -> (&ExactRef, &ExactRef) {
        (&self.edge.old_plan_ref, &self.edge.new_plan_ref)
    }
    pub(crate) fn matches_scope(&self, scope: &k::LinkedSelectionScope) -> Result<()> {
        let (old, new) = self.edge.plans();
        require(
            scope.old_batch_ref == old.batch_ref
                && scope.new_batch_ref == new.batch_ref
                && scope.old_vector_ref == old.authorized_batch_vector_ref
                && scope.new_vector_ref == new.authorized_batch_vector_ref
                && scope.predecessor == self.edge.predecessor
                && scope.replacement == self.edge.replacement
                && scope.unaffected.len() == 3
                && scope.unaffected.iter().all(|pin| {
                    old.roles.iter().any(|role| {
                        role.caller == pin.role.caller
                            && role.ticket_ref == pin.role.task_ref
                            && role.ticket_revision == pin.ticket_revision
                            && role.scope_ref == pin.scope_ref
                            && role.source_basis_ref == pin.role.source_constraints_ref
                    })
                }),
            "team_controller_selection_binding",
        )
    }
    pub(super) fn select(
        host: &impl TrustedSelectionHost,
        old: &Plan,
        new: &Plan,
        predecessor: &Caller,
        replacement: &Caller,
    ) -> Result<Self> {
        old.validate()?;
        new.validate()?;
        require(
            old.workspace_binding == new.workspace_binding
                && old.authority_id == new.authority_id
                && old.coordination_authority_id == new.coordination_authority_id
                && old.run_id == new.run_id
                && old.owner_ref == new.owner_ref
                && old.profile_ref == new.profile_ref
                && old.report_selection_ref == new.report_selection_ref
                && old.limits == new.limits
                && old.selection_authority_ref != new.selection_authority_ref
                && old.batch_ref != new.batch_ref
                && old.authorized_batch_vector_ref != new.authorized_batch_vector_ref,
            "team_controller_selection_binding",
        )?;
        let prior = old.roles.iter().find(|r| r.caller == *predecessor);
        let next = new.roles.iter().find(|r| r.caller == *replacement);
        let (Some(prior), Some(next)) = (prior, next) else {
            return Err(crate::Error("team_controller_selection_binding"));
        };
        require(
            predecessor.authority_id == replacement.authority_id
                && predecessor.run_id == replacement.run_id
                && predecessor.assignment_id == replacement.assignment_id
                && predecessor.attempt_id != replacement.attempt_id
                && prior.purpose == next.purpose
                && !old.roles.iter().any(|r| r.caller == *replacement)
                && [&next.keys.reserve, &next.keys.admit, &next.keys.cancel]
                    .iter()
                    .all(|key| {
                        old.roles.iter().all(|r| {
                            ![&r.keys.reserve, &r.keys.admit, &r.keys.cancel].contains(key)
                        })
                    })
                && old
                    .roles
                    .iter()
                    .filter(|r| r.caller != *predecessor)
                    .eq(new.roles.iter().filter(|r| r.caller != *replacement)),
            "team_controller_selection_binding",
        )?;
        let edge = PlanEdge {
            old_plan_ref: reference(Domain::Plan, old)?,
            new_plan_ref: reference(Domain::Plan, new)?,
            old: old.clone(),
            new: new.clone(),
            predecessor: predecessor.clone(),
            replacement: replacement.clone(),
        };
        require(
            host.approve(&edge),
            "team_controller_selection_unauthorized",
        )?;
        // Raw canonical-data checksum, deliberately not a new T hash domain.
        let commitment = n::raw_sha256(&encode(&edge)?);
        Ok(Self { edge, commitment })
    }

    pub(super) fn edge(&self) -> &PlanEdge {
        &self.edge
    }

    pub(super) fn commitment(&self) -> &str {
        &self.commitment
    }
}

/// Constructed only while borrowing the original owned Child with dispatch
/// quiesced. Journal accepts this sealed predecessor proof only for Stage.
pub(super) struct SelectionStage<'a> {
    edge: &'a SelectedPlanLineage,
    engine: &'a k::NativeCoordination,
    proof: &'a k::LinkedSelectionProof,
    now: u64,
}
impl SelectionStage<'_> {
    pub(super) fn validate(
        &self,
        guard: &WorkspaceGuard,
        unit: &super::budget::ControlUnit,
    ) -> Result<()> {
        self.edge.matches_scope(self.proof.scope())?;
        require(
            self.proof.selection_records()?.is_none(),
            "team_controller_selection_binding",
        )?;
        self.proof
            .validate_with_guard(self.engine, guard, self.now, &*unit.native_budget()?)
            .map_err(|_| crate::Error("team_controller_native_unknown"))
    }
    pub(super) fn edge(&self) -> &SelectedPlanLineage {
        self.edge
    }
    pub(super) fn no_execution(&self) -> bool {
        self.proof.predecessor_no_execution()
    }
    pub(super) fn revision(&self) -> u64 {
        self.proof.predecessor_revision()
    }
}

pub(super) fn pending_role(caller: Caller, revision: u64) -> types::RoleState {
    types::RoleState {
        caller,
        assignment_revision: revision,
        selection: None,
        operations: types::Operations {
            reserve: None,
            admit: None,
            cancel: None,
        },
        reservation_ref: None,
        admission_ref: None,
        seal_ref: None,
        result_artifact_ref: None,
        evidence_refs: vec![],
        consumption_ref: None,
        verification_ref: None,
        human_decision_ref: None,
    }
}

/// One original-owner selection, not a Run or permit factory. A durable Stage
/// precedes both ordinary K mutators. No error rolls back a spent selection.
#[derive(Clone)]
pub(crate) struct LinkedSelectionRequest {
    pub scope: k::LinkedSelectionScope,
    pub declaration: k::types::DeclareSlot,
}
pub(super) struct ActiveSelectionContext<'a>(&'a super::effect::LiveOwner);
pub(super) struct SelectionQuiescence<'a> {
    _pool: &'a super::worker::WorkerPool,
    gate: &'a super::host::ExecutionGate,
    _dispatch: std::sync::MutexGuard<'a, usize>,
}
impl super::effect::LiveOwner {
    pub(super) fn active_selection<'a>(
        &'a self,
        pool: &'a super::worker::WorkerPool,
    ) -> Result<(ActiveSelectionContext<'a>, SelectionQuiescence<'a>)> {
        require(pool.is_empty(), "team_controller_selection_busy")?;
        Ok((
            ActiveSelectionContext(self),
            SelectionQuiescence {
                _pool: pool,
                gate: self.gate(),
                _dispatch: self.gate().quiesce()?,
            },
        ))
    }
}
pub(super) struct ConfirmedPlanSelection(Plan);
#[cfg(test)]
pub(super) enum TestSelectionEngine<'a> {
    Active(&'a mut k::NativeCoordination),
    Shared(&'a std::cell::RefCell<k::NativeCoordination>),
}
#[cfg(test)]
impl TestSelectionEngine<'_> {
    fn read<T>(&self, f: impl FnOnce(&k::NativeCoordination) -> T) -> T {
        match self {
            Self::Active(engine) => f(engine),
            Self::Shared(engine) => f(&engine.borrow()),
        }
    }
    fn mutate<T>(&mut self, f: impl FnOnce(&mut k::NativeCoordination) -> T) -> T {
        match self {
            Self::Active(engine) => f(engine),
            Self::Shared(engine) => f(&mut engine.borrow_mut()),
        }
    }
}
// Test parents share K with an independent history callback. Only the K
// mutator holds an exclusive borrow; journal callbacks may read that same K.
macro_rules! selection_read {
    ($engine:ident, |$value:ident| $body:expr) => {{
        #[cfg(test)]
        {
            $engine.read(|$value| $body)
        }
        #[cfg(not(test))]
        {
            let $value = &*$engine;
            $body
        }
    }};
}
macro_rules! selection_mutate {
    ($engine:ident, |$value:ident| $body:expr) => {{
        #[cfg(test)]
        {
            $engine.mutate(|$value| $body)
        }
        #[cfg(not(test))]
        {
            let $value = &mut *$engine;
            $body
        }
    }};
}
impl ConfirmedPlanSelection {
    pub(super) fn consume(self) -> Plan {
        self.0
    }
}
#[allow(clippy::too_many_arguments)]
pub(super) fn switch_plan_active(
    active: ActiveSelectionContext<'_>,
    quiescence: &SelectionQuiescence<'_>,
    expected_checkpoint: &ExactRef,
    journal: &super::journal::Journal,
    engine: &mut k::NativeCoordination,
    request: LinkedSelectionRequest,
    clock: &super::host::Clock,
    port: &mut dyn super::effect::CoordinationPort,
    io: &impl OwnershipLogIo,
) -> Result<ConfirmedPlanSelection> {
    require(
        active.0.gate().same(quiescence.gate),
        "team_controller_selection_binding",
    )?;
    let result = switch_plan_core(
        journal,
        #[cfg(not(test))]
        engine,
        #[cfg(test)]
        TestSelectionEngine::Active(engine),
        request,
        clock,
        port,
        io,
        active.0.gate(),
        Some(expected_checkpoint),
        |prior, limits, now, unit| active.0.selection_check(prior, limits, now, unit),
    );
    if result.is_err() {
        active.0.stop();
    }
    result.map(|(_, plan)| ConfirmedPlanSelection(plan))
}

/// Controlled setup uses the same switch algorithm and real owner/quiescence,
/// but shares the actual K cell with its actor-local historical callback.
#[cfg(all(test, target_os = "linux"))]
#[allow(clippy::too_many_arguments)]
pub(super) fn switch_plan_active_controlled(
    active: ActiveSelectionContext<'_>,
    quiescence: &SelectionQuiescence<'_>,
    expected_checkpoint: &ExactRef,
    journal: &super::journal::Journal,
    engine: &std::cell::RefCell<k::NativeCoordination>,
    request: LinkedSelectionRequest,
    clock: &super::host::Clock,
    port: &mut dyn super::effect::CoordinationPort,
    io: &impl OwnershipLogIo,
    unit: &super::budget::ControlUnit,
    native: &std::sync::Arc<EffectBudget>,
) -> Result<ConfirmedPlanSelection> {
    require(
        active.0.gate().same(quiescence.gate),
        "team_controller_selection_binding",
    )?;
    let result = (|| {
        require(
            std::sync::Arc::ptr_eq(unit.controlled_native_budget()?, native)
                && std::sync::Arc::ptr_eq(&unit.stop().flag(), &active.0.gate().stop_flag().flag()),
            "team_controller_native_unit_binding",
        )?;
        switch_plan_with_unit(
            journal,
            TestSelectionEngine::Shared(engine),
            request,
            clock,
            port,
            io,
            Some(expected_checkpoint),
            unit,
            native.as_ref(),
            |prior, limits, now, unit| active.0.selection_check(prior, limits, now, unit),
        )
    })();
    if result.is_err() {
        active.0.stop();
    }
    result.map(|(_, plan)| ConfirmedPlanSelection(plan))
}

#[cfg(test)]
pub(super) fn switch_plan(
    host: &mut super::host::OwnedHost,
    journal: &super::journal::Journal,
    engine: &std::rc::Rc<std::cell::RefCell<k::NativeCoordination>>,
    request: LinkedSelectionRequest,
    clock: &super::host::Clock,
    port: &mut dyn super::effect::CoordinationPort,
    io: &impl OwnershipLogIo,
) -> Result<types::MutationResult> {
    journal.bind_gate(host.gate.clone());
    let gate = host.gate.clone();
    let _dispatch = gate.quiesce()?;
    let result = switch_plan_core(
        journal,
        TestSelectionEngine::Shared(engine),
        request,
        clock,
        port,
        io,
        &gate,
        None,
        |prior, limits, now, unit| host.selection_check(prior, limits, now, unit),
    );
    if result.is_err() {
        host.close();
        host.cleanup(std::time::Instant::now() + std::time::Duration::from_secs(2))?;
    }
    result.map(|(result, _)| result)
}
#[allow(clippy::too_many_arguments)]
fn switch_plan_core(
    journal: &super::journal::Journal,
    #[cfg(not(test))] engine: &mut k::NativeCoordination,
    #[cfg(test)] engine: TestSelectionEngine<'_>,
    request: LinkedSelectionRequest,
    clock: &super::host::Clock,
    port: &mut dyn super::effect::CoordinationPort,
    io: &impl OwnershipLogIo,
    gate: &super::host::ExecutionGate,
    expected_checkpoint: Option<&ExactRef>,
    selection_check: impl FnMut(
        &types::Checkpoint,
        &Limits,
        u64,
        &super::budget::ControlUnit,
    ) -> Result<()>,
) -> Result<(types::MutationResult, Plan)> {
    let unit = super::budget::ControlUnit::new(
        std::time::Instant::now() + std::time::Duration::from_secs(3),
        gate.stop_flag().clone(),
    )?;
    let budget = EffectBudget::new(unit.deadline(), unit.stop().flag())?;
    switch_plan_with_unit(
        journal,
        engine,
        request,
        clock,
        port,
        io,
        expected_checkpoint,
        &unit,
        &budget,
        selection_check,
    )
}

#[allow(clippy::too_many_arguments)]
fn switch_plan_with_unit(
    journal: &super::journal::Journal,
    #[cfg(not(test))] engine: &mut k::NativeCoordination,
    #[cfg(test)] mut engine: TestSelectionEngine<'_>,
    request: LinkedSelectionRequest,
    clock: &super::host::Clock,
    port: &mut dyn super::effect::CoordinationPort,
    io: &impl OwnershipLogIo,
    expected_checkpoint: Option<&ExactRef>,
    unit: &super::budget::ControlUnit,
    budget: &EffectBudget,
    mut selection_check: impl FnMut(
        &types::Checkpoint,
        &Limits,
        u64,
        &super::budget::ControlUnit,
    ) -> Result<()>,
) -> Result<(types::MutationResult, Plan)> {
    let LinkedSelectionRequest { scope, declaration } = request;
    let guard = unit.guard(journal.root())?;
    let h = journal.load_with_unit(&guard, unit)?;
    require(
        h.pending.is_none() && h.admissions_spent() < 4,
        "team_controller_selection_spent",
    )?;
    let prior = h
        .latest
        .ok_or(crate::Error("team_controller_owner_unavailable"))?;
    if let Some(expected) = expected_checkpoint {
        require(
            reference(Domain::Checkpoint, &prior)? == *expected,
            "team_controller_selection_binding",
        )?;
    }
    let edge = journal.selection_for_scope(&prior.plan_ref, &scope)?;
    let (old, new) = edge.edge().plans();
    let now = clock.now()?;
    selection_check(&prior, &old.limits, now, unit)?;
    drop(guard);
    let proof = selection_read!(engine, |engine| engine.controller_linked_selection(
        scope.clone(),
        k::LinkedSelectionMode::Predecessor,
        now,
        budget,
    ))
    .map_err(|_| crate::Error("team_controller_native_unknown"))?;
    require(
        declaration.caller == scope.replacement
            && declaration.previous_attempt_id.as_ref() == Some(&scope.predecessor.attempt_id)
            && new.roles.iter().any(|r| {
                r.caller == declaration.caller
                    && r.ticket_ref == declaration.ticket_ref
                    && r.ticket_revision == declaration.ticket_revision
                    && r.scope_ref == declaration.scope_ref
            }),
        "team_controller_selection_binding",
    )?;
    let old_row = prior
        .roles
        .iter()
        .find(|r| r.caller == scope.predecessor)
        .ok_or(crate::Error("team_controller_selection_binding"))?;
    require(
        old_row.assignment_revision == proof.predecessor_revision(),
        "team_controller_selection_binding",
    )?;
    let mut next = prior.clone();
    next.plan_ref = edge.refs().1.clone();
    next.next_gate = "linked-selection".into();
    next.roles.retain(|r| r.caller != scope.predecessor);
    next.roles.push(pending_role(
        scope.replacement.clone(),
        proof
            .predecessor_revision()
            .checked_add(1)
            .filter(|r| *r <= SAFE)
            .ok_or(crate::Error("team_controller_overflow"))?,
    ));
    next.roles.sort_by(|a, b| a.caller.cmp(&b.caller));
    let key = format!("selection-{}", edge.refs().1.sha256);
    let record = super::effect::checkpoint_record(&prior, next, key.clone(), now, None, None)?;
    selection_read!(engine, |engine| {
        let sealed = SelectionStage {
            edge,
            engine,
            proof: &proof,
            now,
        };
        journal.stage_selection(record, &sealed, unit, io)
    })?;
    proof
        .check(clock.now()?, budget)
        .map_err(|_| crate::Error("team_controller_native_unknown"))?;
    // Immutable proof borrows end before either mutable K call; no WS guard
    // is held across these existing budgeted publishers.
    let base = proof.revision();
    let freshness_ms = proof.freshness_ms();
    drop(proof);
    for (id, revision, control) in [
        (
            format!("linked-bind-{}", new.batch_ref.sha256),
            base,
            k::types::Control::BindBatch(k::types::BindBatch {
                batch_ref: new.batch_ref.clone(),
                authorized_batch_vector_ref: new.authorized_batch_vector_ref.clone(),
                previous_batch_ref: Some(old.batch_ref.clone()),
                freshness_ms,
            }),
        ),
        (
            format!("linked-declare-{}", new.batch_ref.sha256),
            base + 2,
            k::types::Control::DeclareSlot(Box::new(declaration)),
        ),
    ] {
        selection_check(&prior, &old.limits, clock.now()?, unit)?;
        let request = k::Request {
            contract: k::CONTRACT.into(),
            authority_id: old.coordination_authority_id.clone(),
            request_id: id,
            expected_revision: revision,
            at_unix_ms: now,
            control,
        };
        let raw = encode(&request)?;
        let result = selection_mutate!(engine, |engine| port.apply(engine, &raw, budget))
            .map_err(|_| crate::Error("team_controller_native_unknown"))?;
        require(
            result.durability == k::types::Durability::Committed
                && result.receipt.outcome == k::types::Outcome::Recorded,
            "team_controller_native_unknown",
        )?;
    }
    let current_now = clock.now()?;
    let proof = selection_read!(engine, |engine| engine.controller_linked_selection(
        scope,
        k::LinkedSelectionMode::Current,
        current_now,
        budget,
    ))
    .map_err(|error| {
        #[cfg(test)]
        eprintln!(
            "T_SELECTION_CURRENT reason={:?} remaining_ms={}",
            error.reason,
            unit.deadline()
                .saturating_duration_since(std::time::Instant::now())
                .as_millis()
        );
        let _ = error;
        crate::Error("team_controller_native_unknown")
    })?;
    selection_check(&prior, &old.limits, clock.now()?, unit)?;
    let result = selection_read!(engine, |engine| journal.confirm_selection(
        &key,
        engine,
        &proof,
        clock.now()?,
        unit,
        io
    ))?;
    require(
        result.durability == types::Durability::Committed,
        "team_controller_storage_uncertain",
    )?;
    proof
        .check(clock.now()?, budget)
        .map_err(|_| crate::Error("team_controller_native_unknown"))?;
    selection_check(&prior, &old.limits, clock.now()?, unit)?;
    Ok((result, new.clone()))
}
