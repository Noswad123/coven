//! Controlled setup and receiver-local T history reader. Owner metadata is real;
//! no process, role worker, CurrentEffect or execution latch is released.
pub(crate) use super::journal::{LinkedReadKey, LinkedReadSelection};
use super::{
    budget::{ControlUnit, SharedStop},
    effect,
    host::{self, Clock, ExecutionGate},
    journal::Journal,
    selection::{self, LinkedHistorySource, PlanEdge, SelectedPlanLineage, TrustedSelectionHost},
    types::*,
    *,
};
use crate::{
    coordination::native::{self as k, linked_history_context as read},
    storage::{SystemEvidenceIo, WorkspaceGuard},
};
use std::{
    cell::RefCell,
    path::Path,
    rc::{Rc, Weak},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

pub(crate) struct Units {
    pub t: Arc<ControlUnit>,
    pub k: Arc<k::EffectBudget>,
}
impl Units {
    fn new(allowance: Duration, stop: SharedStop) -> Result<Arc<Self>> {
        let t = Arc::new(ControlUnit::new(Instant::now() + allowance, stop)?);
        let k = read::original_budget(&t)?;
        Ok(Arc::new(Self { t, k }))
    }
    pub(crate) fn check(&self, unit: &ControlUnit) -> Result<()> {
        require(
            std::ptr::eq(unit, self.t.as_ref())
                && Arc::ptr_eq(unit.controlled_native_budget()?, &self.k),
            "linked_read_unit",
        )?;
        self.k.check()?;
        self.t.check()
    }
}
pub(crate) struct SetupUnits {
    pub units: Arc<Units>,
    gate: ExecutionGate,
    allowance: Duration,
}
impl SetupUnits {
    pub(crate) fn new() -> Result<Self> {
        let config = match std::env::var("COVEN_CONTROLLED_METADATA_TIMEOUT_MS") {
            Ok(v) => Some(v),
            Err(std::env::VarError::NotPresent) => None,
            Err(_) => return Err(crate::Error("linked_read_timeout")),
        };
        let allowance = super::local_checkpoint::timeout(config.as_deref())?;
        let gate = ExecutionGate::new();
        let units = Units::new(allowance, gate.stop_flag().clone())?;
        Ok(Self {
            units,
            gate,
            allowance,
        })
    }
}
pub(crate) struct Plans {
    old: Plan,
    new: Plan,
    edge: SelectedPlanLineage,
}
struct Approve<'a>(&'a Plan, &'a Plan);
impl TrustedSelectionHost for Approve<'_> {
    fn approve(&self, e: &PlanEdge) -> bool {
        e.plans() == (self.0, self.1)
    }
}
pub(crate) fn plans(old: Plan, new: Plan, scope: &k::LinkedSelectionScope) -> Result<Plans> {
    let edge = SelectedPlanLineage::select(
        &Approve(&old, &new),
        &old,
        &new,
        &scope.predecessor,
        &scope.replacement,
    )?;
    edge.matches_scope(scope)?;
    Ok(Plans { old, new, edge })
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SetupFault {
    None,
    OwnerGateClosed,
    BusyDispatch,
    RetiredEpoch,
}
#[derive(Default)]
pub(crate) struct Flag(std::sync::atomic::AtomicBool);
impl Flag {
    pub(crate) fn set(&self, value: bool) {
        self.0.store(value, Ordering::Release);
    }
    pub(crate) fn get(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }
}
#[derive(Default)]
pub(crate) struct SetupProbe {
    pub start: Flag,
    pub owner_record: Flag,
    pub live_owner: Flag,
    pub projection: Flag,
    pub quiescent: Flag,
    pub switched: Flag,
}
struct SetupHistory {
    engine: Rc<RefCell<k::NativeCoordination>>,
    scope: k::LinkedSelectionScope,
    units: Arc<Units>,
}
impl LinkedHistorySource for SetupHistory {
    fn history(
        &self,
        edge: &SelectedPlanLineage,
        guard: &WorkspaceGuard,
        unit: &ControlUnit,
    ) -> Result<k::LinkedSelectionProof> {
        self.units.check(unit)?;
        edge.matches_scope(&self.scope)?;
        self.engine
            .borrow()
            .controller_linked_history_with_guard(self.scope.clone(), guard, &self.units.k)
            .map_err(|_| crate::Error("linked_setup_history"))
    }
}
pub(crate) struct SetupResult {
    pub selection: LinkedReadSelection,
    pub units: Arc<Units>,
    pub audit: serde_json::Value,
}
#[allow(clippy::too_many_arguments)]
pub(crate) fn setup(
    setup: SetupUnits,
    engine: &Rc<RefCell<k::NativeCoordination>>,
    scope: &k::LinkedSelectionScope,
    plans: Plans,
    inventory: &Path,
    request: selection::LinkedSelectionRequest,
    port: &mut dyn effect::CoordinationPort,
    registry: &k::ControllerSelectionGeneration,
    root: &Path,
    cached: bool,
    fault: SetupFault,
    probe: &SetupProbe,
) -> Result<SetupResult> {
    let SetupUnits {
        units,
        gate,
        allowance,
    } = setup;
    let history = Rc::new(SetupHistory {
        engine: engine.clone(),
        scope: scope.clone(),
        units: units.clone(),
    });
    let caller = super::journal::TrustedControllerCaller::controlled_linked(
        root,
        inventory,
        vec![plans.old.clone(), plans.new.clone()],
        vec![plans.edge],
        Some(history.clone()),
        true,
    )?;
    let journal = Rc::new(Journal::new(caller));
    let request_start = Request {
        contract: CONTRACT.into(),
        authority_id: plans.old.authority_id.clone(),
        request_id: "linked-run".into(),
        expected_revision: 0,
        at_unix_ms: 10,
        operation: Operation::Run,
        payload: RequestPayload::Run(PlanSelector {
            plan_ref: reference(Domain::Plan, &plans.old)?,
        }),
    };
    let (start, mut secret) = host::starting(&plans.old, request_start)?;
    let owner = host::owner_record(
        &start,
        &reference(Domain::Owner, &"controlled-inprocess-owner")?,
        "0".repeat(64),
        10,
    )?;
    let started = journal.start(start, secret, &owner, &units.t, &SystemEvidenceIo);
    secret.fill(0);
    let (result, permit) = started?;
    require(
        result.durability == Durability::Committed,
        "linked_setup_start",
    )?;
    let permit = permit.ok_or(crate::Error("linked_setup_start_permit"))?;
    probe.start.set(true);
    let result = journal.apply(owner, &units.t, &SystemEvidenceIo)?;
    require(
        result.durability == Durability::Committed,
        "linked_setup_owner_record",
    )?;
    probe.owner_record.set(true);
    if fault == SetupFault::OwnerGateClosed {
        gate.close();
    }
    let owner = effect::LiveOwner::from_start(permit, &journal, gate.clone(), &units.t)?;
    probe.live_owner.set(true);
    effect::import_checkpoint(
        &journal,
        &engine.borrow(),
        "linked-old-projection".into(),
        10,
        &units.t,
    )?;
    probe.projection.set(true);
    let guard = units.t.guard(root)?;
    let old = journal.load_with_unit(&guard, &units.t)?;
    require(
        old.frames == 6
            && old.latest.as_ref().is_some_and(|c| {
                c.owner_ref.is_some()
                    && c.roles
                        .iter()
                        .any(|r| r.caller == scope.predecessor && r.assignment_revision == 1)
            }),
        "linked_setup_old_projection",
    )?;
    let expected = reference(Domain::Checkpoint, old.latest.as_ref().unwrap())?;
    drop(old);
    drop(guard);
    let busy = if fault == SetupFault::BusyDispatch {
        Some(gate.operation()?)
    } else {
        None
    };
    if fault == SetupFault::RetiredEpoch {
        registry.invalidate();
    }
    let pool = super::worker::WorkerPool::new();
    let (active, quiescence) = owner.active_selection(&pool)?;
    probe.quiescent.set(true);
    let clock = Clock::Controlled(Arc::new(AtomicU64::new(10)));
    let selected = selection::switch_plan_active_controlled(
        active,
        &quiescence,
        &expected,
        &journal,
        engine.as_ref(),
        request,
        &clock,
        port,
        &SystemEvidenceIo,
        &units.t,
        &units.k,
    )?;
    require(
        selected.consume() == plans.new,
        "linked_setup_selected_plan",
    )?;
    probe.switched.set(true);
    drop(quiescence);
    drop(pool);
    drop(busy);
    let guard = units.t.guard(root)?;
    let final_history = journal.load_with_unit(&guard, &units.t)?;
    let cp = final_history
        .latest
        .as_ref()
        .ok_or(crate::Error("linked_setup_latest"))?;
    require(
        final_history.frames == 8
            && cp.revision == 7
            && cp.plan_ref == reference(Domain::Plan, &plans.new)?
            && cp.owner_ref.is_some()
            && cp
                .roles
                .iter()
                .any(|r| r.caller == scope.replacement && r.assignment_revision == 2),
        "linked_setup_final_history",
    )?;
    let mut audit = serde_json::json!({"t_frames":final_history.frames,"checkpoint":cp,"inventory":journal.test_inventory()?,"latch_attempted":gate.latch_attempted()});
    drop(final_history);
    drop(guard);
    drop(owner);
    require(
        gate.closed() && units.t.check().is_err(),
        "linked_setup_gate_not_retired",
    )?;
    drop(history);
    let journal =
        Rc::try_unwrap(journal).map_err(|_| crate::Error("linked_setup_journal_alias"))?;
    let selection = journal.export_linked_read(cached)?;
    // A distinct read request, not renewed setup authority. The original K
    // issuer/registry/allocator remain in the actor, not in this new unit.
    let read_units = Units::new(allowance, SharedStop::new())?;
    require(
        !Arc::ptr_eq(&units.t.stop().flag(), &read_units.t.stop().flag())
            && units.t.check().is_err()
            && read_units.t.check().is_ok(),
        "linked_read_setup_stop_reused",
    )?;
    audit["setup_stop_closed"] = true.into();
    audit["read_unit_independent"] = true.into();
    Ok(SetupResult {
        selection,
        units: read_units,
        audit,
    })
}
pub(crate) struct Binding {
    journal: Weak<Journal>,
    key: Arc<LinkedReadKey>,
}
impl Binding {
    pub(crate) fn check_foreign(
        &self,
        key: &Arc<LinkedReadKey>,
        edge: &SelectedPlanLineage,
    ) -> Result<()> {
        let (old, new) = edge.edge().plans();
        let (a, b) = edge.edge().callers();
        let foreign = SelectedPlanLineage::select(&Approve(old, new), old, new, a, b)?;
        self.check(key, Some(&foreign))
    }
    pub(crate) fn check(
        &self,
        key: &Arc<LinkedReadKey>,
        edge: Option<&SelectedPlanLineage>,
    ) -> Result<()> {
        require(Arc::ptr_eq(key, &self.key), "linked_read_target")?;
        let journal = self
            .journal
            .upgrade()
            .ok_or(crate::Error("linked_read_journal_retired"))?;
        if let Some(edge) = edge {
            require(
                journal.original_linked_edge(edge),
                "linked_read_foreign_edge",
            )?;
        }
        Ok(())
    }
}
pub(crate) struct Close {
    key: Arc<LinkedReadKey>,
    phase: Arc<read::PhaseKey>,
}
impl Close {
    pub(crate) fn matches(&self, key: &Arc<LinkedReadKey>, phase: &Arc<read::PhaseKey>) -> bool {
        Arc::ptr_eq(key, &self.key) && Arc::ptr_eq(phase, &self.phase)
    }
}
pub(crate) fn load(
    selection: LinkedReadSelection,
    source: Rc<read::Context>,
    fault: read::Fault,
) -> Result<(serde_json::Value, Close)> {
    let units = source.units().clone();
    let guard = units.t.guard(selection.root())?;
    source.check_resources(&guard)?;
    let key = selection.key();
    let (journal, opened_key) = Journal::open_linked_read(selection, source.clone(), &guard)?;
    require(Arc::ptr_eq(&key, &opened_key), "linked_read_opener")?;
    source.arm(Binding {
        journal: Rc::downgrade(&journal),
        key: key.clone(),
    })?;
    source.note_load();
    let history = journal.load_with_unit(&guard, &units.t)?; // The ONE target load.
    require(
        history.frames == 8
            && history
                .latest
                .as_ref()
                .is_some_and(|c| c.revision == 7 && c.owner_ref.is_some()),
        "linked_read_result",
    )?;
    require(
        journal.linked_publications() == 0 && source.write_delta() == 0,
        "linked_read_unexpected_publication",
    )?;
    let result = serde_json::json!({"frames":history.frames,"checkpoint":history.latest,"calls":source.calls(),"loads":source.loads(),
        "target_k_publications":source.write_delta(),"target_t_publications":journal.linked_publications()});
    source.inject_tail(fault)?;
    source.check_resources(&guard)?; // No load or callback in this close.
    units.check(&units.t)?;
    source.pure()?;
    let close = Close {
        key,
        phase: source.phase_key(),
    };
    drop(history);
    drop(guard);
    drop(journal);
    Ok((result, close))
}
pub(crate) fn raw_denials(
    selection: &LinkedReadSelection,
    source: &Rc<read::Context>,
) -> Result<()> {
    // Construct no Journal and acquire no history grant. Raw APIs must reject
    // even with a genuine independently selected edge and original unit/guard.
    let unit = &source.units().t;
    let guard = unit.guard(selection.root())?;
    let edge = selection.edge()?;
    require(
        source
            .history(edge, &guard, unit)
            .err()
            .is_some_and(|e| e.code() == "linked_read_raw_proof_denied"),
        "linked_read_raw_escape",
    )?;
    require(
        source.history_settlement(edge, &guard, unit).is_err(),
        "linked_read_settlement_escape",
    )?;
    let mut called = false;
    require(
        source
            .with_history_settlement(edge, &guard, unit, &mut |_| {
                called = true;
                Ok(())
            })
            .is_err()
            && !called,
        "linked_read_settlement_callback",
    )
}
