//! Sealed native claim gateway. K metadata and worker ACKs are not T permits.
use super::{
    budget::*,
    host::{Clock, ExecutionGate},
    journal::{Journal, StartPermit},
    publication::OwnershipLogIo,
    types::*,
    worker::*,
    *,
};
use crate::{
    coordination::native::{self as k, CurrentEffect, EffectBudget, NativeCoordination},
    storage::SystemEvidenceIo,
};
use std::{
    fs::File,
    sync::{Arc, Mutex},
    time::Instant,
};
#[cfg(test)]
pub(super) fn phase_diagnostic(
    deadline: Instant,
    phase: &'static str,
    detail: std::fmt::Arguments<'_>,
) {
    if super::publication::experiment().is_ok_and(|e| e.timing) {
        eprintln!(
            "T_NORMAL_PHASE pid={} phase={phase} remaining_ms={} {detail}",
            std::process::id(),
            deadline
                .saturating_duration_since(Instant::now())
                .as_millis(),
        );
    }
}
/// Selects the existing K publisher, not another mutator or authority policy.
/// Controlled durable sources also maintain their independent ownership witness.
pub(crate) trait CoordinationPort {
    fn service_current(
        &mut self,
        _engine: &mut NativeCoordination,
        _request: &k::Request,
        _grant: k::SemanticAuthorization<'_>,
        _clock: &dyn k::SemanticClock,
        _budget: &EffectBudget,
    ) -> k::types::NativeResult<k::types::MutationReport> {
        Err(k::types::Error {
            contract: k::CONTRACT.into(),
            outcome: k::types::ErrorOutcome::Unknown,
            reason: k::types::Reason::Unauthorized,
            prior_receipt_ref: None,
        })
    }
    #[cfg(test)]
    fn select_native_read(
        &mut self,
        _engine: &NativeCoordination,
        _header: &k::types::ImportHeader,
        _budget: &EffectBudget,
    ) -> k::types::NativeResult<()> {
        Ok(())
    }
    fn service(
        &mut self,
        engine: &mut NativeCoordination,
        request: &k::Request,
        grant: k::SemanticAuthorization<'_>,
        budget: &EffectBudget,
    ) -> k::types::NativeResult<k::types::MutationReport> {
        engine.controller_service(request, grant, budget)
    }
    fn apply(
        &mut self,
        engine: &mut NativeCoordination,
        raw: &[u8],
        budget: &EffectBudget,
    ) -> k::types::NativeResult<k::types::MutationReport>;
    fn import(
        &mut self,
        engine: &mut NativeCoordination,
        header: k::types::ImportHeader,
        evidence: &crate::native_profile::VerifiedNativeEvidence,
        budget: &EffectBudget,
    ) -> k::types::NativeResult<k::types::MutationReport>;
}
pub(super) struct ServiceCoordinationPort;
impl CoordinationPort for ServiceCoordinationPort {
    fn apply(
        &mut self,
        engine: &mut NativeCoordination,
        raw: &[u8],
        budget: &EffectBudget,
    ) -> k::types::NativeResult<k::types::MutationReport> {
        engine.controller_apply(raw, budget)
    }
    fn import(
        &mut self,
        engine: &mut NativeCoordination,
        header: k::types::ImportHeader,
        evidence: &crate::native_profile::VerifiedNativeEvidence,
        budget: &EffectBudget,
    ) -> k::types::NativeResult<k::types::MutationReport> {
        engine.controller_import_native(header, evidence, budget)
    }
}
impl k::SemanticClock for Clock {
    fn now_unix_ms(&self) -> Result<u64> {
        self.now()
    }
}

/// A selected controlled reader shares this absolute deadline in EVERY nested
/// binding/read callback. Enrollment is private, never a wire assertion.
type ReaderWindow = (Instant, Arc<std::sync::atomic::AtomicBool>);
pub(crate) struct ReaderDeadline(Arc<Mutex<Option<ReaderWindow>>>);
impl ReaderDeadline {
    #[cfg(test)]
    fn new() -> Self {
        Self(Arc::new(Mutex::new(None)))
    }
    #[cfg(test)]
    pub(crate) fn controlled_is_unenrolled(&self) -> bool {
        self.0.lock().unwrap().is_none()
    }
    #[cfg(test)]
    pub(crate) fn controlled_check_budget(&self, budget: &EffectBudget) -> Result<()> {
        self.check()?;
        let window = self
            .0
            .lock()
            .map_err(|_| crate::Error("team_reader_unqualified"))?;
        require(
            window
                .as_ref()
                .is_some_and(|(deadline, stop)| budget.same_unit(*deadline, stop)),
            "team_reader_unqualified",
        )
    }
    pub(super) fn check(&self) -> Result<()> {
        let d = self
            .0
            .lock()
            .map_err(|_| crate::Error("team_reader_unqualified"))?;
        require(
            d.as_ref().is_some_and(|(deadline, stop)| {
                Instant::now() < *deadline && !stop.load(std::sync::atomic::Ordering::Acquire)
            }),
            "team_reader_deadline",
        )
    }
    pub(super) fn enroll(&self, unit: &ControlUnit) -> Result<()> {
        unit.check()?;
        *self
            .0
            .lock()
            .map_err(|_| crate::Error("team_reader_unqualified"))? =
            Some((unit.deadline(), unit.stop().flag()));
        Ok(())
    }
    #[cfg(test)]
    pub(crate) fn controlled_enroll(&self, deadline: Instant) {
        self.controlled_enroll_with_stop(
            deadline,
            Arc::new(std::sync::atomic::AtomicBool::new(false)),
        );
    }
    #[cfg(test)]
    pub(crate) fn controlled_enroll_with_stop(
        &self,
        deadline: Instant,
        stop: Arc<std::sync::atomic::AtomicBool>,
    ) {
        *self.0.lock().unwrap() = Some((deadline, stop));
    }
}

/// Allocation only: no reader, profile, consent, stop flag or deadline is armed.
#[cfg(test)]
pub(crate) fn controlled_unenrolled_readers() -> Vec<Arc<ReaderDeadline>> {
    (0..4).map(|_| Arc::new(ReaderDeadline::new())).collect()
}

#[cfg(test)]
pub(crate) fn controlled_reader(
    inner: Box<dyn crate::native_profile::trust::SelectedRead>,
) -> (
    Box<dyn crate::native_profile::trust::SelectedRead>,
    Arc<ReaderDeadline>,
) {
    let deadline = Arc::new(ReaderDeadline::new());
    (
        controlled_reader_with_deadline(inner, deadline.clone()),
        deadline,
    )
}
#[cfg(test)]
pub(crate) fn controlled_reader_with_deadline(
    inner: Box<dyn crate::native_profile::trust::SelectedRead>,
    deadline: Arc<ReaderDeadline>,
) -> Box<dyn crate::native_profile::trust::SelectedRead> {
    use crate::native_profile::{
        Mode, StoreBinding,
        trust::{ReadOperation, SelectedRead},
    };
    struct ControlledQualifiedReaderSource {
        inner: Box<dyn SelectedRead>,
        deadline: Arc<ReaderDeadline>,
    }
    impl SelectedRead for ControlledQualifiedReaderSource {
        fn provenance(&self) -> Mode {
            Mode::Controlled
        }
        fn check_binding(&self, root: &File, binding: &StoreBinding) -> Result<()> {
            require(
                self.inner.provenance() == Mode::Controlled,
                "team_reader_unqualified",
            )?;
            // Provisioning performs only this controlled local binding check.
            // Native reads below always require an enrolled absolute deadline.
            if self
                .deadline
                .0
                .lock()
                .map_err(|_| crate::Error("team_reader_unqualified"))?
                .is_some()
            {
                self.deadline.check()?;
            }
            loop {
                match self.inner.check_binding(root, binding) {
                    Err(e) if e.code() == "workspace_lock_busy" => {
                        self.deadline.check()?;
                        std::thread::sleep(std::time::Duration::from_millis(1));
                    }
                    result => return result,
                }
            }
        }
        fn read(
            &self,
            root: &File,
            binding: &StoreBinding,
            operation: ReadOperation,
            request: &[u8],
        ) -> Result<Vec<u8>> {
            self.deadline.check()?;
            // This selected synthetic Runtime uses zero-wait local guard probes.
            // Contention retries are read-only and share the original unit;
            // this does not qualify a generic NativeRead adapter.
            let response = loop {
                match self.inner.read(root, binding, operation, request) {
                    Err(e) if e.code() == "workspace_lock_busy" => {
                        self.deadline.check()?;
                        std::thread::sleep(std::time::Duration::from_millis(1));
                    }
                    result => break result?,
                }
            };
            self.deadline.check()?;
            require(response.len() <= MIB, "team_reader_limit")?;
            Ok(response)
        }
    }
    Box::new(ControlledQualifiedReaderSource { inner, deadline })
}
/// Only the selected controlled reader implementation can enroll this capability.
/// No production default or constructor from a profile/ref/boolean is provided.
pub(super) struct QualifiedReader<'a> {
    profile: &'a crate::native_profile::NativeProfile,
    deadline: &'a ReaderDeadline,
}
impl<'a> QualifiedReader<'a> {
    pub(super) fn selected(
        profile: &'a crate::native_profile::NativeProfile,
        deadline: &'a ReaderDeadline,
    ) -> Result<Self> {
        require(
            profile.data().mode == crate::native_profile::Mode::Controlled,
            "team_reader_unqualified",
        )?;
        deadline.check()?;
        Ok(Self { profile, deadline })
    }
    #[cfg(test)]
    pub(super) fn controlled(
        profile: &'a crate::native_profile::NativeProfile,
        deadline: &'a ReaderDeadline,
    ) -> Self {
        Self { profile, deadline }
    }
    pub(super) fn enroll(
        &self,
        profile: &crate::native_profile::NativeProfile,
        unit: &ControlUnit,
    ) -> Result<()> {
        require(
            std::ptr::eq(self.profile, profile),
            "team_reader_unqualified",
        )?;
        self.deadline.enroll(unit)
    }
}

pub(super) struct LiveOwner {
    handle: Handle,
    owner_ref: Option<ExactRef>,
    _lock: File,
    gate: ExecutionGate,
    deadline: Instant,
    wall_deadline: u64,
    last_wall: std::cell::Cell<u64>,
    finalization: std::cell::RefCell<Option<super::resource_join::FinalizationSender>>,
    start_claim: ExactRef,
    report_selection: Option<ExactRef>,
    report_issued: std::cell::Cell<bool>,
}
impl LiveOwner {
    pub(super) fn claim_report_scope(&self) -> Result<()> {
        require(
            !self.report_issued.replace(true),
            "dispatcher_reporter_scope_spent",
        )
    }
    pub(super) fn owner_reference(&self) -> Result<ExactRef> {
        self.owner_ref
            .clone()
            .ok_or(crate::Error("dispatcher_owner_missing"))
    }
    pub(super) fn report_selection(&self) -> Result<ExactRef> {
        self.report_selection
            .clone()
            .ok_or(crate::Error("dispatcher_report_selection_missing"))
    }
    pub(super) fn report_scope(&self) -> Result<super::resource_join::ReportLaneScope> {
        super::resource_join::ReportLaneScope::issued(self)
    }
    pub(super) fn finalization_requested(&self) -> bool {
        self.finalization.borrow().is_some()
    }
    pub(super) fn finish_resources(
        &self,
        pool: super::worker::WorkerPool,
        monitor: super::host::StopMonitor,
        reporter: super::resource_join::ReportLaneClosed,
        deadline: Instant,
    ) -> Result<()> {
        let sender = self
            .finalization
            .borrow_mut()
            .take()
            .ok_or(crate::Error("dispatcher_no_finalization_custody"))?;
        let proof = super::resource_join::ResourceJoinProof::terminal(
            pool,
            monitor,
            reporter,
            super::resource_join::JoinBinding {
                gate: &self.gate,
                handle: &self.handle,
                owner: self
                    .owner_ref
                    .clone()
                    .ok_or(crate::Error("dispatcher_owner_missing"))?,
                start: self.start_claim.clone(),
                report_selection: self.report_selection()?,
            },
        )?;
        sender.send(proof, deadline)
    }
    pub(super) fn from_bootstrap(mut context: super::host::OwnedHostContext) -> Self {
        let finalization = context.take_finalization();
        let start_claim = context.start_claim();
        let report_selection = Some(context.report_selection());
        let (lock, handle, checkpoint, deadline, gate) = context.into_parts();
        Self {
            handle,
            owner_ref: checkpoint.owner_ref,
            _lock: lock,
            gate,
            deadline,
            wall_deadline: checkpoint.deadline_unix_ms,
            last_wall: std::cell::Cell::new(checkpoint.started_at_unix_ms),
            finalization: std::cell::RefCell::new(finalization),
            start_claim,
            report_selection,
            report_issued: std::cell::Cell::new(false),
        }
    }
    pub(super) fn gate(&self) -> &ExecutionGate {
        &self.gate
    }
    pub(super) fn deadline(&self) -> Instant {
        self.deadline
    }
    pub(super) fn last_wall(&self) -> u64 {
        self.last_wall.get()
    }
    pub(super) fn from_start(
        permit: StartPermit,
        journal: &Journal,
        gate: ExecutionGate,
        unit: &ControlUnit,
    ) -> Result<Self> {
        require(permit.valid(), "team_controller_binding")?;
        let lock = journal.batch_lock()?;
        let guard = unit.guard(journal.root())?;
        let h = journal.load_with_unit(&guard, unit)?;
        let c = h
            .latest
            .as_ref()
            .ok_or(crate::Error("team_controller_owner_unavailable"))?;
        require(
            c.handle_ref.as_ref() == Some(&reference(Domain::Handle, &permit.handle)?)
                && c.owner_ref.is_some()
                && !c.stop_requested,
            "team_controller_owner_unavailable",
        )?;
        journal.bind_gate(gate.clone());
        Ok(Self {
            handle: permit.handle.clone(),
            owner_ref: c.owner_ref.clone(),
            _lock: lock,
            gate,
            deadline: permit.deadline(),
            wall_deadline: c.deadline_unix_ms,
            last_wall: std::cell::Cell::new(c.started_at_unix_ms),
            finalization: std::cell::RefCell::new(None),
            report_selection: None,
            report_issued: std::cell::Cell::new(false),
            start_claim: reference(Domain::Claim, &permit.claim)?,
        })
    }
    pub(super) fn stop(&self) {
        self.gate.close();
    }
    /// Callback-free validation of the SUPPLIED unit, never a new allowance or
    /// an admission-floor check. Used after an actual semantic call and witness.
    pub(super) fn semantic_postcheck(&self, unit: &ControlUnit, now: u64) -> Result<()> {
        let result = (|| {
            unit.check()?;
            self.clock_check(now)?;
            require(
                self.owner_ref.is_some()
                    && self.deadline.saturating_duration_since(Instant::now()) > cleanup_bound()
                    && self.wall_deadline.saturating_sub(now) > cleanup_bound().as_millis() as u64,
                "team_controller_owner_unavailable",
            )?;
            drop(self.gate.lock_open()?);
            unit.check()
        })();
        if result.is_err() {
            self.stop();
        }
        result
    }
    pub(super) fn selection_check(
        &self,
        checkpoint: &Checkpoint,
        limits: &Limits,
        now: u64,
        unit: &ControlUnit,
    ) -> Result<()> {
        unit.check()?;
        self.clock_check(now)?;
        let floor = admit_floor(limits)?;
        require(
            self.owner_ref.is_some()
                && checkpoint.owner_ref == self.owner_ref
                && checkpoint.handle_ref == Some(reference(Domain::Handle, &self.handle)?)
                && !checkpoint.stop_requested
                && checkpoint.deadline_unix_ms == self.wall_deadline
                && checkpoint.deadline_unix_ms.saturating_sub(now) >= floor.as_millis() as u64
                && self.deadline.saturating_duration_since(Instant::now()) >= floor,
            "team_controller_owner_unavailable",
        )?;
        drop(self.gate.lock_open()?);
        Ok(())
    }
    pub(super) fn handle(&self) -> &Handle {
        &self.handle
    }
    pub(super) fn unit(&self, deadline: Instant) -> Result<ControlUnit> {
        let execution_end = self
            .deadline
            .checked_sub(cleanup_bound())
            .ok_or(crate::Error("team_controller_deadline"))?;
        ControlUnit::new(deadline.min(execution_end), self.gate.stop_flag().clone())
    }
    pub(super) fn unit_at(&self, deadline: Instant, now: u64) -> Result<ControlUnit> {
        let result = (|| {
            self.clock_check(now)?;
            require(
                self.wall_deadline.saturating_sub(now) > cleanup_bound().as_millis() as u64,
                "team_controller_deadline",
            )?;
            self.unit(deadline)
        })();
        if result.is_err() {
            self.stop();
        }
        result
    }
    fn clock_check(&self, now: u64) -> Result<()> {
        require(
            now >= self.last_wall.get()
                && now < self.wall_deadline
                && Instant::now() < self.deadline,
            "team_controller_clock_regression_or_deadline",
        )?;
        self.last_wall.set(now);
        Ok(())
    }
    pub(super) fn poll_workers(
        &self,
        workers: &mut WorkerPool,
        clock: &Clock,
    ) -> Result<Vec<(WorkerId, WorkerPoll)>> {
        let result = (|| {
            self.clock_check(clock.now()?)?;
            require(
                self.deadline.saturating_duration_since(Instant::now()) > cleanup_bound()
                    && self.wall_deadline.saturating_sub(self.last_wall.get())
                        > cleanup_bound().as_millis() as u64,
                "team_controller_deadline",
            )?;
            workers.poll(&self.unit(Instant::now() + std::time::Duration::from_millis(250))?)
        })();
        if result.is_err() {
            self.stop();
            workers.begin_stop();
        }
        result
    }
}
impl Drop for LiveOwner {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Fields are module-private. The journal can consume the sealed transition but
/// no caller can install a native fact or turn a DTO into this token.
pub(super) struct InternalOperationCheckpoint<'a> {
    record: Record,
    future: usize,
    future_frames: usize,
    proof: Option<(&'a NativeCoordination, k::ControllerProjection)>,
}
impl InternalOperationCheckpoint<'_> {
    pub(super) fn settles(&self, caller: &n::wire::Caller) -> bool {
        self.proof
            .as_ref()
            .is_some_and(|(_, proof)| proof.terminal(caller) || proof.no_execution(caller))
    }
    pub(super) fn validate(
        &self,
        guard: &crate::storage::WorkspaceGuard,
        unit: &ControlUnit,
    ) -> Result<()> {
        require(
            self.record.checkpoint.phase != Phase::Completed
                || self
                    .proof
                    .as_ref()
                    .is_some_and(|(_, proof)| proof.completed()),
            "team_controller_terminal_proof_required",
        )?;
        if let Some((engine, proof)) = &self.proof {
            engine
                .controller_validate_projection(proof, guard, &*unit.native_budget()?)
                .map_err(|error| {
                    #[cfg(test)]
                    phase_diagnostic(
                        unit.deadline(),
                        "checkpoint_projection_validation_error",
                        format_args!("reason={:?}", error.reason),
                    );
                    let _ = error;
                    crate::Error("team_controller_native_unknown")
                })?;
        }
        Ok(())
    }
    pub(super) fn record(&self) -> &Record {
        &self.record
    }
    pub(super) fn reservation(&self) -> (usize, usize) {
        (self.future, self.future_frames)
    }
}
pub(super) struct EffectPermit {
    lease: Option<super::host::DispatchLease>,
    claim: Claim,
    secret: [u8; 32],
    request: Vec<u8>,
    pin: k::ControllerSelectionSnapshot,
    execution_window: Option<(u64, u64)>,
    claimed_at: u64,
    worker_binding: String,
    selected_provider: Option<serde_json::Value>,
}
pub(super) struct AuthorizedInvocation(Option<super::host::DispatchLease>);
#[cfg(test)]
pub(super) fn controlled_producer_invocation() -> AuthorizedInvocation {
    AuthorizedInvocation(None)
}
impl Drop for EffectPermit {
    fn drop(&mut self) {
        self.secret.fill(0);
    }
}
fn worker_binding(claim: &Claim, prepared: &ExactRef, request: &[u8]) -> Result<String> {
    Ok(n::raw_sha256(&encode(&(
        reference(Domain::Claim, claim)?,
        prepared,
        n::raw_sha256(request),
    ))?))
}
pub(super) fn freeze_input(permit: &EffectPermit, root: &std::path::Path) -> Result<WorkerInput> {
    WorkerInput::freeze(root, &permit.request, permit.worker_binding.clone())
}

pub(super) fn checkpoint_record(
    prior: &Checkpoint,
    mut checkpoint: Checkpoint,
    key: String,
    now: u64,
    claim: Option<Claim>,
    cleanup_scope: Option<CleanupScope>,
) -> Result<Record> {
    checkpoint.revision = prior
        .revision
        .checked_add(2)
        .filter(|v| *v <= SAFE)
        .ok_or(crate::Error("team_controller_overflow"))?;
    let payload = CheckpointPayload {
        previous_checkpoint_ref: reference(Domain::Checkpoint, prior)?,
        checkpoint: checkpoint.clone(),
        handle: None,
        claim: claim.clone(),
        owner: None,
        cleanup_scope: cleanup_scope.clone(),
    };
    Ok(Record {
        request: JournalRequest {
            contract: CONTRACT.into(),
            authority_id: prior.authority_id.clone(),
            request_id: key,
            expected_revision: checkpoint.revision - 1,
            at_unix_ms: now,
            operation: JournalOperation::Checkpoint,
            payload: JournalPayload::Checkpoint(Box::new(payload)),
        },
        checkpoint,
        handle: None,
        claim,
        owner: None,
        cleanup_scope,
    })
}
fn operation(op: k::types::PilotOperation) -> NativeOperation {
    match op {
        k::types::PilotOperation::Reserve => NativeOperation::Reserve,
        k::types::PilotOperation::Admit => NativeOperation::Admit,
        k::types::PilotOperation::Cancel => NativeOperation::Cancel,
    }
}
fn op_mut(role: &mut RoleState, op: NativeOperation) -> &mut Option<RoleStateOp> {
    match op {
        NativeOperation::Reserve => &mut role.operations.reserve,
        NativeOperation::Admit => &mut role.operations.admit,
        NativeOperation::Cancel => &mut role.operations.cancel,
    }
}

/// Actual guarded K projection, after K's verifier/import path. Kept private to
/// this proof checker; no entrypoint accepts a caller-supplied Progress DTO.
fn native_facts(
    journal: &Journal,
    engine: &NativeCoordination,
    prior: &Checkpoint,
    now: u64,
    unit: &ControlUnit,
) -> Result<(Checkpoint, k::ControllerProjection)> {
    let plan = journal.plan(&prior.plan_ref)?;
    let query = k::types::ProgressQuery {
        contract: k::CONTRACT.into(),
        authority_id: plan.coordination_authority_id.clone(),
        batch_ref: plan.batch_ref.clone(),
        now_unix_ms: now,
        max_age_ms: plan.limits.batch_ms,
    };
    let budget = unit.native_budget()?;
    let proof = engine
        .controller_projection(&query, &budget)
        .map_err(|error| {
            #[cfg(test)]
            phase_diagnostic(
                unit.deadline(),
                "native_facts_projection_error",
                format_args!("reason={:?}", error.reason),
            );
            let _ = error;
            crate::Error("team_controller_native_unknown")
        })?;
    let next = map_native_facts(journal, prior, &proof, now, unit)?;
    Ok((next, proof))
}

// Acquisition differs for a local owned capsule; mapping never does.
pub(super) fn map_native_facts(
    journal: &Journal,
    prior: &Checkpoint,
    proof: &k::ControllerProjection,
    _now: u64,
    unit: &ControlUnit,
) -> Result<Checkpoint> {
    let plan = journal.plan(&prior.plan_ref)?;
    let p = proof.progress();
    unit.check()?;
    require(
        p.authority_id == plan.coordination_authority_id
            && p.workspace_binding == plan.workspace_binding
            && p.batch_ref == plan.batch_ref
            && p.authorized_batch_vector_ref == plan.authorized_batch_vector_ref
            && p.attempts.len() == 4,
        "team_controller_binding",
    )?;
    let mut next = prior.clone();
    for role in &mut next.roles {
        let a = p
            .attempts
            .iter()
            .find(|a| a.caller == role.caller)
            .ok_or(crate::Error("team_controller_binding"))?;
        #[cfg(test)]
        if a.publication != k::types::Publication::Confirmed {
            let slot = plan
                .roles
                .iter()
                .position(|selected| selected.caller == role.caller);
            phase_diagnostic(
                unit.deadline(),
                "native_facts_role_publication",
                format_args!("slot={slot:?} publication={:?}", a.publication),
            );
        }
        require(
            a.publication == k::types::Publication::Confirmed
                || (a.publication == k::types::Publication::Absent
                    && a.assignment_revision == 0
                    && role.operations.reserve.is_none()
                    && role.operations.admit.is_none()),
            "team_controller_native_unknown",
        )?;
        role.assignment_revision = a.assignment_revision;
        role.selection = a.selection.clone();
        role.reservation_ref = a.reservation_ref.clone();
        role.admission_ref = a.admission_ref.clone();
        role.seal_ref = a.seal_ref.clone();
        role.result_artifact_ref = p
            .rows
            .iter()
            .find(|r| r.caller == role.caller)
            .and_then(|r| r.result_artifact_ref.clone());
        let semantic = proof
            .semantics(&role.caller)
            .ok_or(crate::Error("team_controller_native_unknown"))
            .inspect_err(|_| {
                #[cfg(test)]
                {
                    let slot = plan
                        .roles
                        .iter()
                        .position(|selected| selected.caller == role.caller);
                    phase_diagnostic(
                        unit.deadline(),
                        "native_facts_semantics_missing",
                        format_args!("slot={slot:?}"),
                    );
                }
            })?;
        role.evidence_refs = semantic.evidence.clone();
        role.consumption_ref = semantic.consumption.clone();
        role.verification_ref = semantic.verification.clone();
        role.human_decision_ref = semantic.human.clone();
        for op in [
            &mut role.operations.reserve,
            &mut role.operations.admit,
            &mut role.operations.cancel,
        ]
        .into_iter()
        .flatten()
        {
            if let Some(receipt) = proof.receipt(&role.caller, &op.request_id, &op.request_sha256) {
                op.receipt_ref = Some(receipt.clone());
                op.state = OpState::Known;
            } else if op.claim_ref.is_some() {
                op.state = OpState::Unknown;
            }
        }
    }
    next.composition_vector_ref = proof.composition().clone();
    if !next.stop_requested {
        let role = |purpose| {
            plan.roles
                .iter()
                .find(|r| r.purpose == purpose)
                .and_then(|r| next.roles.iter().find(|state| state.caller == r.caller))
        };
        let contributors: Vec<_> = plan
            .roles
            .iter()
            .filter(|r| r.purpose == Purpose::Contribute)
            .filter_map(|r| next.roles.iter().find(|state| state.caller == r.caller))
            .collect();
        let phase = if proof.completed() {
            Some((Phase::Completed, "none"))
        } else if role(Purpose::Verify).is_some_and(|r| r.seal_ref.is_some()) {
            Some((Phase::AwaitingHuman, "explicit-review-and-human-decision"))
        } else if role(Purpose::Compose).is_some_and(|r| r.seal_ref.is_some()) {
            Some((Phase::Verifying, "independent-verifier"))
        } else if role(Purpose::Compose).is_some_and(|r| {
            r.selection
                .as_ref()
                .is_some_and(|s| s.composition_vector_ref.is_some())
        }) {
            Some((Phase::Composing, "native-candidate"))
        } else if contributors.len() == 2 && contributors.iter().all(|r| r.seal_ref.is_some()) {
            Some((Phase::InputReview, "input-review"))
        } else if contributors.iter().any(|r| r.operations.admit.is_some()) {
            Some((Phase::Contributing, "native-contributor-results"))
        } else if role(Purpose::Compose).is_some_and(|r| r.reservation_ref.is_some()) {
            Some((Phase::ComposerReserved, "contributors"))
        } else {
            None
        };
        if let Some((phase, gate)) = phase {
            next.phase = phase;
            next.next_gate = gate.into();
        }
    }
    if next.stop_requested
        && next.roles.iter().all(|r| {
            proof.terminal(&r.caller)
                || proof.no_execution(&r.caller)
                || (proof.unprepared(&r.caller)
                    && r.operations.reserve.is_none()
                    && r.operations.admit.is_none())
        })
    {
        next.phase = Phase::Stopped;
        next.next_gate = "none".into();
    }
    Ok(next)
}

pub(super) struct FrozenEffect<'a> {
    initial: CurrentEffect<'a>,
    prepared_key: String,
    bytes: Vec<u8>,
    claim_deadline: Instant,
}
pub(super) struct EffectContext<'a, 'r> {
    pub owner: &'a LiveOwner,
    pub reader: &'a QualifiedReader<'r>,
    pub unit: &'a ControlUnit,
    pub clock: &'a Clock,
}
impl<'a> FrozenEffect<'a> {
    pub(super) fn freeze(
        engine: &'a NativeCoordination,
        key: &str,
        prepared: &ExactRef,
        reader: &QualifiedReader<'_>,
        now: u64,
        unit: &ControlUnit,
    ) -> Result<Self> {
        reader.deadline.enroll(unit)?;
        let budget = EffectBudget::new(unit.deadline(), unit.stop().flag())?;
        let initial = engine
            .controller_current_effect(key, prepared, now, &budget)
            .map_err(|_| crate::Error("team_controller_native_unknown"))?;
        Self::freeze_current(initial, key, reader, now, unit)
    }
    /// Consume metadata within its original unit; invoke still revalidates after claim.
    pub(super) fn freeze_current(
        initial: CurrentEffect<'a>,
        key: &str,
        reader: &QualifiedReader<'_>,
        now: u64,
        unit: &ControlUnit,
    ) -> Result<Self> {
        initial.check(
            now,
            &EffectBudget::new(unit.deadline(), unit.stop().flag())?,
        )?;
        reader.enroll(initial.profile(), unit)?;
        let bytes = encode(initial.request())?;
        let op = initial.effect();
        require(
            initial.request()["request_id"] == op.request_ref.id
                && initial.request()["caller"] == serde_json::json!(op.caller)
                && op.request_sha256 == op.request_ref.sha256,
            "team_controller_binding",
        )?;
        Ok(Self {
            initial,
            prepared_key: key.into(),
            bytes,
            claim_deadline: unit.deadline(),
        })
    }
    pub(super) fn claim(
        &self,
        journal: &Journal,
        engine: &NativeCoordination,
        context: &EffectContext<'_, '_>,
        io: &impl OwnershipLogIo,
    ) -> Result<Option<EffectPermit>> {
        let EffectContext {
            owner,
            reader,
            unit,
            clock,
        } = *context;
        let lease = owner.gate.operation()?;
        require(
            unit.deadline() == self.claim_deadline,
            "team_controller_renewed_claim_unit",
        )?;
        reader.enroll(self.initial.profile(), unit)?;
        drop(owner.gate.lock_open()?);
        let guard = unit.guard(journal.root())?;
        let h = journal.load_with_unit(&guard, unit)?;
        let prior = h
            .latest
            .as_ref()
            .ok_or(crate::Error("team_controller_authority_unknown"))?
            .clone();
        drop(guard);
        require(
            prior.handle_ref.as_ref() == Some(&reference(Domain::Handle, &owner.handle)?)
                && !prior.stop_requested,
            "team_controller_owner_unavailable",
        )?;
        let e = self.initial.effect();
        let kind = operation(e.operation);
        require(
            kind != NativeOperation::Cancel,
            "team_controller_cleanup_scope_required",
        )?;
        let plan = journal.plan(&prior.plan_ref)?;
        enroll_limits(&plan.limits)?;
        let role = plan
            .roles
            .iter()
            .find(|r| r.caller == e.caller)
            .ok_or(crate::Error("team_controller_binding"))?;
        let key = match kind {
            NativeOperation::Reserve => &role.keys.reserve,
            NativeOperation::Admit => &role.keys.admit,
            NativeOperation::Cancel => unreachable!(),
        };
        require(
            *key == e.request_ref.id
                && (kind != NativeOperation::Admit
                    || self.initial.request()["payload"]["provider"]
                        == serde_json::json!(role.provider))
                && serde_json::json!(role.store_binding_ref)
                    == serde_json::json!(self.initial.profile().data().store_binding_ref),
            "team_controller_binding",
        )?;
        let now = clock.now()?;
        if let Err(e) = owner.clock_check(now) {
            owner.stop();
            return Err(e);
        }
        let floor = if kind == NativeOperation::Admit {
            admit_floor(&plan.limits)?
        } else {
            cleanup_bound() + std::time::Duration::from_secs(12)
        };
        require(
            now >= prior.started_at_unix_ms
                && prior.deadline_unix_ms.saturating_sub(now) >= floor.as_millis() as u64,
            "team_controller_deadline",
        )?;
        require(
            owner.deadline.saturating_duration_since(Instant::now()) >= floor,
            "team_controller_deadline",
        )?;
        let (mut next, proof) = native_facts(journal, engine, &prior, now, unit)?;
        let state = next
            .roles
            .iter_mut()
            .find(|r| r.caller == e.caller)
            .unwrap();
        require(
            state.assignment_revision == e.assignment_revision,
            "team_controller_binding",
        )?;
        require(
            op_mut(state, kind).is_none(),
            "team_controller_effect_spent",
        )?;
        let secret = super::host::random()?;
        let claim = Claim {
            handle_ref: reference(Domain::Handle, &owner.handle)?,
            cleanup_scope_ref: None,
            kind: if kind == NativeOperation::Reserve {
                ClaimKind::Reserve
            } else {
                ClaimKind::Admit
            },
            caller: Some(e.caller.clone()),
            request_ref: e.request_ref.clone(),
            request_sha256: e.request_sha256.clone(),
            profile_ref: serde_json::from_value(self.initial.profile().profile_ref().clone())?,
            store_binding_ref: Some(role.store_binding_ref.clone()),
            assignment_revision: Some(e.assignment_revision),
            secret_sha256: n::raw_sha256(&secret),
        };
        *op_mut(state, kind) = Some(RoleStateOp {
            operation: kind,
            request_id: key.clone(),
            request_ref: e.request_ref.clone(),
            request_sha256: e.request_sha256.clone(),
            prepared_ref: self.initial.prepared_ref().clone(),
            claim_ref: Some(reference(Domain::Claim, &claim)?),
            receipt_ref: None,
            state: OpState::Claimed,
        });
        let record = checkpoint_record(
            &prior,
            next,
            format!("claim-{}", reference(Domain::Claim, &claim)?.sha256),
            now,
            Some(claim.clone()),
            None,
        )?;
        let future = outcome_bound(&record, journal.selected_plan_bounds())?;
        let internal = InternalOperationCheckpoint {
            record,
            future,
            future_frames: 16,
            proof: Some((engine, proof)),
        };
        let (result, fresh) = journal.native_checkpoint(&internal, unit, io)?;
        if !fresh || result.durability != Durability::Committed {
            return Ok(None);
        }
        unit.check()?;
        Ok(Some(EffectPermit {
            lease: Some(lease),
            worker_binding: worker_binding(&claim, self.initial.prepared_ref(), &self.bytes)?,
            claim,
            secret,
            request: self.bytes.clone(),
            pin: self.initial.selection_pin(),
            execution_window: Some((prior.started_at_unix_ms, prior.deadline_unix_ms)),
            claimed_at: now,
            selected_provider: (kind == NativeOperation::Admit)
                .then(|| serde_json::json!(role.provider)),
        }))
    }
    pub(super) fn invoke(
        &self,
        mut permit: EffectPermit,
        engine: &NativeCoordination,
        selected: &SelectedWorker,
        input: WorkerInput,
        context: &EffectContext<'_, '_>,
    ) -> Result<OwnedWorker> {
        let EffectContext {
            owner,
            reader,
            unit,
            clock,
        } = *context;
        reader.enroll(self.initial.profile(), unit)?;
        selected.check()?;
        require(
            selected.matches(self.initial.profile())
                && input.matches(&self.bytes)
                && input.matches_binding(&permit.worker_binding)
                && permit.request == self.bytes
                && permit.claim.secret_sha256 == n::raw_sha256(&permit.secret),
            "team_controller_binding",
        )?;
        let budget = EffectBudget::new(unit.deadline(), unit.stop().flag())?;
        let before_callbacks = clock.now()?;
        if let Err(e) = owner.clock_check(before_callbacks) {
            owner.stop();
            return Err(e);
        }
        let fresh = match engine.controller_current_effect(
            &self.prepared_key,
            self.initial.prepared_ref(),
            before_callbacks,
            &budget,
        ) {
            Ok(current) => current,
            Err(_) => {
                owner.stop();
                return Err(crate::Error("team_controller_native_unknown"));
            }
        };
        require(
            self.initial.same_selection(&fresh)
                && fresh.matches_pin(&permit.pin)
                && (fresh.effect().operation != k::types::PilotOperation::Admit
                    || permit.selected_provider.as_ref()
                        == Some(&fresh.request()["payload"]["provider"]))
                && encode(fresh.request())? == self.bytes,
            "team_controller_binding",
        )?;
        let open = owner.gate.lock_open()?;
        let now = clock.now()?;
        if let Err(e) = owner.clock_check(now) {
            drop(open);
            owner.stop();
            return Err(e);
        }
        let remaining = cleanup_bound()
            + std::time::Duration::from_millis(
                if self.initial.effect().operation == k::types::PilotOperation::Admit {
                    75000
                } else {
                    3000
                },
            );
        require(
            now >= permit.claimed_at
                && owner.deadline.saturating_duration_since(Instant::now()) >= remaining
                && permit.execution_window.is_some_and(|(_, end)| {
                    end.saturating_sub(now) >= remaining.as_millis() as u64
                }),
            "team_controller_deadline",
        )?;
        require(
            permit.claim.handle_ref == reference(Domain::Handle, &owner.handle)?
                && permit
                    .execution_window
                    .is_some_and(|(start, end)| start <= now && now < end),
            "team_controller_owner_unavailable",
        )?;
        self.initial.check(now, &budget)?;
        fresh.check(now, &budget)?;
        // No authority/source/profile callbacks after these final pure checks.
        let authorization = AuthorizedInvocation(permit.lease.take());
        drop(permit);
        OwnedWorker::spawn(selected, input, authorization)
    }
}

pub(super) fn publish_scope(
    journal: &Journal,
    engine: &NativeCoordination,
    scope: &CleanupScope,
    now: u64,
    unit: &ControlUnit,
) -> Result<MutationResult> {
    let guard = unit.guard(journal.root())?;
    let prior = journal
        .load_with_unit(&guard, unit)?
        .latest
        .ok_or(crate::Error("team_controller_authority_unknown"))?;
    drop(guard);
    require(prior.phase != Phase::Completed, "team_controller_completed")?;
    require(
        prior.handle_ref.as_ref() == Some(&scope.handle_ref)
            && now >= scope.issued_at_unix_ms
            && now < scope.deadline_unix_ms,
        "team_controller_cleanup_scope",
    )?;
    let (mut next, proof) = native_facts(journal, engine, &prior, now, unit)?;
    next.stop_requested = true;
    next.phase = Phase::Stopping;
    next.next_gate = "owned-cleanup".into();
    let record = checkpoint_record(
        &prior,
        next,
        format!("cleanup-{}", scope.generation),
        now,
        None,
        Some(scope.clone()),
    )?;
    let internal = InternalOperationCheckpoint {
        record,
        future: 0,
        future_frames: 0,
        proof: Some((engine, proof)),
    };
    journal
        .native_checkpoint(&internal, unit, &SystemEvidenceIo)
        .map(|v| v.0)
}

pub(super) fn claim_cancel(
    journal: &Journal,
    current: &CurrentEffect<'_>,
    scope: &CleanupScope,
    now: u64,
    unit: &ControlUnit,
) -> Result<Option<EffectPermit>> {
    require(
        current.effect().operation == k::types::PilotOperation::Cancel
            && scope.issued_at_unix_ms <= now
            && now < scope.deadline_unix_ms,
        "team_controller_cleanup_scope",
    )?;
    let guard = unit.guard(journal.root())?;
    let prior = journal
        .load_with_unit(&guard, unit)?
        .latest
        .ok_or(crate::Error("team_controller_authority_unknown"))?;
    drop(guard);
    require(prior.phase != Phase::Completed, "team_controller_completed")?;
    let plan = journal.plan(&prior.plan_ref)?;
    require(
        prior.handle_ref.as_ref() == Some(&scope.handle_ref) && scope.batch_ref == plan.batch_ref,
        "team_controller_binding",
    )?;
    let e = current.effect();
    let role = plan
        .roles
        .iter()
        .find(|r| r.caller == e.caller)
        .ok_or(crate::Error("team_controller_binding"))?;
    require(
        role.keys.cancel == e.request_ref.id
            && role.store_binding_ref == current.profile().data().store_binding_ref,
        "team_controller_binding",
    )?;
    let mut next = prior.clone();
    let state = next
        .roles
        .iter_mut()
        .find(|r| r.caller == e.caller)
        .unwrap();
    if state.operations.cancel.is_some() {
        return Ok(None);
    }
    require(
        state.assignment_revision == e.assignment_revision,
        "team_controller_binding",
    )?;
    let secret = super::host::random()?;
    let claim = Claim {
        handle_ref: scope.handle_ref.clone(),
        cleanup_scope_ref: Some(reference(Domain::Cleanup, scope)?),
        kind: ClaimKind::Cancel,
        caller: Some(e.caller.clone()),
        request_ref: e.request_ref.clone(),
        request_sha256: e.request_sha256.clone(),
        profile_ref: serde_json::from_value(current.profile().profile_ref().clone())?,
        store_binding_ref: Some(role.store_binding_ref.clone()),
        assignment_revision: Some(e.assignment_revision),
        secret_sha256: n::raw_sha256(&secret),
    };
    state.operations.cancel = Some(RoleStateOp {
        operation: NativeOperation::Cancel,
        request_id: e.request_ref.id.clone(),
        request_ref: e.request_ref.clone(),
        request_sha256: e.request_sha256.clone(),
        prepared_ref: current.prepared_ref().clone(),
        claim_ref: Some(reference(Domain::Claim, &claim)?),
        receipt_ref: None,
        state: OpState::Claimed,
    });
    next.stop_requested = true;
    next.phase = Phase::Stopping;
    let record = checkpoint_record(
        &prior,
        next,
        format!("cancel-claim-{}", reference(Domain::Claim, &claim)?.sha256),
        now,
        Some(claim.clone()),
        Some(scope.clone()),
    )?;
    let internal = InternalOperationCheckpoint {
        future: outcome_bound(&record, journal.selected_plan_bounds())?,
        record,
        future_frames: 16,
        proof: None,
    };
    let (result, fresh) = journal.native_checkpoint(&internal, unit, &SystemEvidenceIo)?;
    if !fresh || result.durability != Durability::Committed {
        return Ok(None);
    }
    Ok(Some(EffectPermit {
        lease: None,
        worker_binding: worker_binding(
            &claim,
            current.prepared_ref(),
            &encode(current.request())?,
        )?,
        claim,
        secret,
        request: encode(current.request())?,
        pin: current.selection_pin(),
        execution_window: None,
        claimed_at: now,
        selected_provider: None,
    }))
}

pub(super) struct CancelContext<'a, 'p> {
    pub scope: &'a CleanupScope,
    pub reader: QualifiedReader<'p>,
    pub unit: &'a ControlUnit,
    pub clock: &'a Clock,
}
pub(super) fn invoke_cancel(
    permit: EffectPermit,
    current: &CurrentEffect<'_>,
    selected: &SelectedWorker,
    input: WorkerInput,
    context: &CancelContext<'_, '_>,
) -> Result<OwnedWorker> {
    let CancelContext {
        scope, unit, clock, ..
    } = context;
    context.reader.enroll(current.profile(), unit)?;
    selected.check()?;
    require(
        current.matches_pin(&permit.pin)
            && current.effect().operation == k::types::PilotOperation::Cancel
            && selected.matches(current.profile())
            && input.matches(&permit.request)
            && input.matches_binding(&permit.worker_binding)
            && encode(current.request())? == permit.request
            && permit.claim.cleanup_scope_ref == Some(reference(Domain::Cleanup, scope)?)
            && permit.claim.secret_sha256 == n::raw_sha256(&permit.secret),
        "team_controller_binding",
    )?;
    let budget = EffectBudget::new(unit.deadline(), unit.stop().flag())?;
    let now = clock.now()?;
    require(
        scope.issued_at_unix_ms <= now && now >= permit.claimed_at && now < scope.deadline_unix_ms,
        "team_controller_cleanup_scope",
    )?;
    current.check(now, &budget)?;
    drop(permit);
    OwnedWorker::spawn(selected, input, AuthorizedInvocation(None))
}

fn outcome_bound(record: &Record, plans: &[Plan]) -> Result<usize> {
    // Encode the worst allowed checkpoint outcome, including two copies in the
    // internal request and maximum escaped IDs. Eight pairs cover bounded
    // unknown/receipt/terminal outcomes plus scope, cancel and final publication.
    let mut max = record.clone();
    let rf = ExactRef {
        id: "\u{1}".repeat(128),
        sha256: "f".repeat(64),
    };
    let caller = plans
        .iter()
        .flat_map(|plan| &plan.roles)
        .map(|r| &r.caller)
        .max_by_key(|c| encode(c).map_or(usize::MAX, |b| b.len()))
        .ok_or(crate::Error("team_controller_binding"))?
        .clone();
    let generated = ExactRef {
        id: "f".repeat(64),
        sha256: "f".repeat(64),
    };
    max.checkpoint.next_gate = "\u{1}".repeat(128);
    for role in &mut max.checkpoint.roles {
        let selected: Vec<_> = plans
            .iter()
            .flat_map(|p| &p.roles)
            .filter(|r| {
                r.caller.authority_id == role.caller.authority_id
                    && r.caller.run_id == role.caller.run_id
                    && r.caller.assignment_id == role.caller.assignment_id
            })
            .collect();
        require(!selected.is_empty(), "team_controller_binding")?;
        role.caller = selected
            .iter()
            .map(|r| &r.caller)
            .max_by_key(|caller| encode(caller).map_or(usize::MAX, |b| b.len()))
            .ok_or(crate::Error("team_controller_binding"))?
            .clone();
        role.assignment_revision = SAFE;
        role.selection = Some(k::types::Selection {
            packet_ref: rf.clone(),
            source_manifest_ref: rf.clone(),
            context_ref: rf.clone(),
            inputs_ref: rf.clone(),
            composition_vector_ref: Some(rf.clone()),
            candidate: Some(k::types::CandidateBinding {
                caller: caller.clone(),
                assignment_revision: SAFE,
                seal_ref: rf.clone(),
                result_artifact_ref: rf.clone(),
                source_manifest_ref: rf.clone(),
            }),
        });
        role.reservation_ref = Some(rf.clone());
        role.admission_ref = Some(rf.clone());
        role.seal_ref = Some(rf.clone());
        role.result_artifact_ref = Some(rf.clone());
        for kind in [
            NativeOperation::Reserve,
            NativeOperation::Admit,
            NativeOperation::Cancel,
        ] {
            // These IDs cannot grow to arbitrary escaped wire IDs: the gateway
            // binds pilot keys to this immutable Plan, and K/T preparation and
            // claim refs are generated SHA256 identities. Native receipt/result
            // IDs and future selected source refs retain their full wire maxima.
            let key = selected
                .iter()
                .map(|selected| match kind {
                    NativeOperation::Reserve => &selected.keys.reserve,
                    NativeOperation::Admit => &selected.keys.admit,
                    NativeOperation::Cancel => &selected.keys.cancel,
                })
                .max_by_key(|key| encode(key).map_or(usize::MAX, |b| b.len()))
                .ok_or(crate::Error("team_controller_binding"))?
                .clone();
            *op_mut(role, kind) = Some(RoleStateOp {
                operation: kind,
                request_id: key.clone(),
                request_ref: ExactRef {
                    id: key,
                    sha256: "f".repeat(64),
                },
                request_sha256: "f".repeat(64),
                prepared_ref: generated.clone(),
                claim_ref: Some(generated.clone()),
                receipt_ref: Some(rf.clone()),
                state: OpState::Withheld,
            });
        }
        role.evidence_refs = (0..5)
            .map(|i| ExactRef {
                id: format!("{i}{}", "f".repeat(63)),
                sha256: "f".repeat(64),
            })
            .collect();
        role.consumption_ref = Some(generated.clone());
        role.verification_ref = Some(generated.clone());
        role.human_decision_ref = Some(generated.clone());
    }
    max.checkpoint.composition_vector_ref = Some(rf.clone());
    max.request.request_id = "\u{1}".repeat(128);
    max.cleanup_scope = Some(CleanupScope {
        handle_ref: rf.clone(),
        batch_ref: rf.clone(),
        generation: "\u{1}".repeat(128),
        cancellation_authority_ref: rf.clone(),
        issued_at_unix_ms: SAFE - 240000,
        deadline_unix_ms: SAFE,
    });
    if let Some(claim) = &mut max.claim {
        claim.caller = Some(caller);
        claim.profile_ref = rf.clone();
        claim.request_ref = rf.clone();
        claim.store_binding_ref = Some(rf.clone());
        claim.assignment_revision = Some(SAFE);
        claim.cleanup_scope_ref = Some(rf.clone());
        claim.kind = ClaimKind::Cancel;
    }
    if let JournalPayload::Checkpoint(p) = &mut max.request.payload {
        p.checkpoint = max.checkpoint.clone();
        p.claim = max.claim.clone();
        p.cleanup_scope = max.cleanup_scope.clone();
    }
    super::journal::size_pair(&max)?
        .checked_mul(8)
        .ok_or(crate::Error("team_controller_storage_limit"))
}

pub(super) fn import_checkpoint(
    journal: &Journal,
    engine: &NativeCoordination,
    key: String,
    now: u64,
    unit: &ControlUnit,
) -> Result<MutationResult> {
    import_checkpoint_with_state(journal, engine, key, now, unit).map(|(result, _)| result)
}
/// The returned state is the exact proof-derived checkpoint submitted for
/// confirmation, never a subsequent fallible read or an execution capability.
pub(super) fn import_checkpoint_with_state(
    journal: &Journal,
    engine: &NativeCoordination,
    key: String,
    now: u64,
    unit: &ControlUnit,
) -> Result<(MutationResult, Checkpoint)> {
    #[cfg(test)]
    let initial_load_started = Instant::now();
    #[cfg(test)]
    phase_diagnostic(
        unit.deadline(),
        "checkpoint_initial_load_start",
        format_args!("reader_context=t_journal"),
    );
    let guard = unit.guard(journal.root()).inspect_err(|error| {
        #[cfg(test)]
        phase_diagnostic(
            unit.deadline(),
            "checkpoint_initial_load_end",
            format_args!(
                "reader_context=t_journal stage=guard status=error elapsed_us={} reason={}",
                initial_load_started.elapsed().as_micros(),
                error.code()
            ),
        );
        let _ = error;
    })?;
    let prior = journal.load_with_unit(&guard, unit).and_then(|history| {
        history
            .latest
            .ok_or(crate::Error("team_controller_authority_unknown"))
    });
    #[cfg(test)]
    phase_diagnostic(
        unit.deadline(),
        "checkpoint_initial_load_end",
        format_args!(
            "reader_context=t_journal stage=load status={} elapsed_us={} reason={:?}",
            if prior.is_ok() { "ok" } else { "error" },
            initial_load_started.elapsed().as_micros(),
            prior.as_ref().err().map(|error| error.code())
        ),
    );
    let prior = prior?;
    drop(guard);
    let (next, proof) = native_facts(journal, engine, &prior, now, unit)?;
    let internal = InternalOperationCheckpoint {
        record: checkpoint_record(&prior, next, key, now, None, None)?,
        future: 0,
        future_frames: 0,
        proof: Some((engine, proof)),
    };
    let (result, _) = journal.native_checkpoint(&internal, unit, &SystemEvidenceIo)?;
    Ok((result, internal.record.checkpoint))
}

/// Controlled test accounting model only: withdraw a T claim against an actual
/// confirmed K preparation/receipt, returning no EffectPermit and invoking no
/// worker. This cannot assert native facts or qualify the normal T pipeline.
#[cfg(test)]
pub(super) fn withdraw_confirmed_effect(
    journal: &Journal,
    engine: &NativeCoordination,
    prepared: &ExactRef,
    unit: &ControlUnit,
) -> Result<MutationResult> {
    let budget = EffectBudget::new(unit.deadline(), unit.stop().flag())?;
    let (request, profile_ref) = engine
        .controller_original_request(prepared, &budget)
        .map_err(|_| crate::Error("team_controller_native_unknown"))?;
    let caller: n::wire::Caller = serde_json::from_value(request["caller"].clone())?;
    let kind = match request["operation"].as_str() {
        Some("reserve") => ClaimKind::Reserve,
        Some("admit") => ClaimKind::Admit,
        _ => return Err(crate::Error("team_controller_binding")),
    };
    let key = request["request_id"]
        .as_str()
        .ok_or(crate::Error("team_controller_binding"))?
        .to_owned();
    let digest = crate::coordination::codec::structured_hash(
        if kind == ClaimKind::Admit {
            "admit"
        } else {
            "reserve"
        },
        &request,
    )?;
    let guard = unit.guard(journal.root())?;
    let prior = journal
        .load_with_unit(&guard, unit)?
        .latest
        .ok_or(crate::Error("team_controller_binding"))?;
    drop(guard);
    let (mut next, proof) = native_facts(journal, engine, &prior, 10, unit)?;
    let receipt = proof
        .receipt(&caller, &key, &digest)
        .ok_or(crate::Error("team_controller_native_unknown"))?
        .clone();
    let plan = journal.plan(&prior.plan_ref)?;
    let role = plan
        .roles
        .iter()
        .find(|r| r.caller == caller)
        .ok_or(crate::Error("team_controller_binding"))?;
    let state = next.roles.iter_mut().find(|r| r.caller == caller).unwrap();
    let claim = Claim {
        handle_ref: prior.handle_ref.clone().unwrap(),
        cleanup_scope_ref: None,
        kind,
        caller: Some(caller),
        request_ref: ExactRef {
            id: key.clone(),
            sha256: digest.clone(),
        },
        request_sha256: digest,
        profile_ref,
        store_binding_ref: Some(role.store_binding_ref.clone()),
        assignment_revision: Some(state.assignment_revision),
        secret_sha256: n::raw_sha256(&super::host::random()?),
    };
    let operation = if kind == ClaimKind::Admit {
        NativeOperation::Admit
    } else {
        NativeOperation::Reserve
    };
    *op_mut(state, operation) = Some(RoleStateOp {
        operation,
        request_id: key,
        request_ref: claim.request_ref.clone(),
        request_sha256: claim.request_sha256.clone(),
        prepared_ref: prepared.clone(),
        claim_ref: Some(reference(Domain::Claim, &claim)?),
        receipt_ref: Some(receipt),
        state: OpState::Known,
    });
    let record = checkpoint_record(
        &prior,
        next,
        format!("withdraw-{}", reference(Domain::Claim, &claim)?.sha256),
        10,
        Some(claim),
        None,
    )?;
    // The producer withdrawals model already-terminal effects, not dispatches
    // needing future outcome/cleanup reservations. The rejected Reserve retains
    // its conservative hold specifically to exercise proof-gated settlement.
    require(
        kind != ClaimKind::Admit
            || record
                .claim
                .as_ref()
                .and_then(|c| c.caller.as_ref())
                .is_some_and(|caller| proof.terminal(caller)),
        "team_controller_native_unknown",
    )?;
    let internal = InternalOperationCheckpoint {
        future: if kind == ClaimKind::Reserve {
            outcome_bound(&record, journal.selected_plan_bounds())?
        } else {
            0
        },
        future_frames: if kind == ClaimKind::Reserve { 16 } else { 0 },
        record,
        proof: Some((engine, proof)),
    };
    journal
        .native_checkpoint(&internal, unit, &SystemEvidenceIo)
        .map(|r| r.0)
}
