//! Normal selected-batch program. Selection supplies capabilities, never native facts.
use super::{budget::*, cleanup, effect::*, host::*, journal::Journal, worker::*, *};
#[path = "run_worker.rs"]
mod native_worker;
use crate::{
    coordination::native::{self as k, types as kt},
    native_profile::ProofSelector,
};
use std::{
    fs::File,
    os::unix::net::UnixStream,
    sync::Arc,
    time::{Duration, Instant},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum InputGate {
    Contributions,
    IndependentReview,
    HumanDecision,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RunControl {
    Bind,
    Declare(usize),
    Finalize(usize),
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Material {
    ComposerReserved,
    Contributing,
    SiblingResult,
    InputReview,
    Compose,
    Verifier,
    Terminal,
    Unknown,
    AwaitOperatorRework,
}

pub(crate) struct NativeInput {
    pub request: serde_json::Value,
    pub executable: File,
    pub source: ExactRef,
    pub build: ExactRef,
    pub reader: Arc<ReaderDeadline>,
    pub profile: ExactRef,
    pub source_manifest: Option<ExactRef>,
    #[cfg(test)]
    pub publication: Option<(File, Vec<u8>)>,
}
pub(crate) enum OperatorCommand {
    Consume(k::Request, k::TrustedContributionReview),
    Exclude(k::Request, k::TrustedRunOwner),
    Review(k::Request, k::TrustedIndependentReview),
    Human(k::Request, k::TrustedHumanDecision),
}
impl OperatorCommand {
    fn selected(&self, gate: InputGate) -> Result<(&k::Request, k::SemanticAuthorization<'_>)> {
        match self {
            Self::Consume(r, g)
                if gate == InputGate::Contributions
                    && matches!(r.control, kt::Control::Consume(_)) =>
            {
                Ok((r, k::SemanticAuthorization::Consume(g)))
            }
            Self::Exclude(r, g)
                if gate == InputGate::Contributions
                    && matches!(r.control, kt::Control::Exclude(_)) =>
            {
                Ok((r, k::SemanticAuthorization::Exclude(g)))
            }
            Self::Review(r, g)
                if gate == InputGate::IndependentReview
                    && matches!(r.control, kt::Control::Verify(_)) =>
            {
                Ok((r, k::SemanticAuthorization::Verify(g)))
            }
            Self::Human(r, g)
                if gate == InputGate::HumanDecision
                    && matches!(r.control, kt::Control::HumanDecision(_)) =>
            {
                Ok((r, k::SemanticAuthorization::Human(g)))
            }
            _ => Err(crate::Error("team_controller_binding")),
        }
    }
}
/// Implementations select actual profiles/sources and typed semantic authorities.
/// They do not implement apply, import, worker invocation or proof verification.
pub(crate) trait NormalInputs {
    fn queued_delegate(
        &mut self,
        _plan: &Plan,
        _delegation: &super::dispatcher::Delegation,
        _engine: &mut k::NativeCoordination,
        _unit: &ControlUnit,
    ) -> Result<()> {
        Err(crate::Error("dispatcher_queued_factory_unsupported"))
    }
    #[cfg(test)]
    fn controlled_selection(&self) -> Option<super::tests::normal::NormalSelection> {
        None
    }
    #[cfg(test)]
    fn controlled_selection_fault(&self) -> u64 {
        0
    }
    fn current_plan(&mut self, _plan: &Plan, unit: &ControlUnit) -> Result<()> {
        unit.check()
    }
    fn linked_selection(
        &mut self,
        _plan: &Plan,
        _unit: &ControlUnit,
    ) -> Result<super::selection::LinkedSelectionRequest> {
        Err(crate::Error("team_controller_selection_unauthorized"))
    }
    fn control(
        &mut self,
        step: RunControl,
        engine: &mut k::NativeCoordination,
        revision: u64,
        now: u64,
        unit: &ControlUnit,
    ) -> Result<k::Request>;
    fn effect(
        &mut self,
        slot: usize,
        operation: kt::PilotOperation,
        engine: &mut k::NativeCoordination,
        now: u64,
        unit: &ControlUnit,
    ) -> Result<NativeInput>;
    fn operator(
        &mut self,
        gate: InputGate,
        engine: &k::NativeCoordination,
        revision: u64,
        now: u64,
        unit: &ControlUnit,
    ) -> Result<Vec<OperatorCommand>>;
    fn cancellation_scope(&mut self, now: u64, unit: &ControlUnit) -> Result<(ExactRef, u64)>;
    #[cfg(test)]
    fn claimed(&mut self, _slot: usize, _operation: kt::PilotOperation) -> Result<()> {
        Ok(())
    }
}
pub(crate) trait NormalReporter: cleanup::OwnedReportLane {
    fn bind_owned_scope(&mut self, _scope: super::resource_join::ReportLaneScope) -> Result<()> {
        Err(crate::Error("dispatcher_reporter_unqualified"))
    }
    fn close_joined_scope(&mut self) -> Result<super::resource_join::ReportLaneClosed> {
        Err(crate::Error("dispatcher_reporter_unqualified"))
    }
    fn start(
        &mut self,
        wall: u64,
        origin: Instant,
        generation: String,
        stopped: Arc<std::sync::atomic::AtomicBool>,
    ) -> Result<()>;
    /// Nonblocking bounded enqueue; errors (including capacity) remain visible.
    fn material(&mut self, event: Material, deadline: Instant) -> Result<()>;
    fn flushed(&mut self) -> Result<bool>;
}
struct Pending {
    id: WorkerId,
    slot: usize,
    input: NativeInput,
    operation: kt::PilotOperation,
    deadline: Instant,
}

impl<'object> cleanup::OwnedReportLane for (&mut (dyn NormalReporter + 'object), &mut StopMonitor) {
    fn request_stop(&mut self) {
        self.0.request_stop();
        self.1.request_stop();
    }
    fn poll_joined(&mut self) -> bool {
        self.0.poll_joined() & self.1.poll_joined()
    }
}

pub(super) struct NormalRun<'a> {
    pub journal: &'a Journal,
    pub plan: Plan,
    pub owner: &'a LiveOwner,
    pub clock: &'a Clock,
    pub engine: &'a mut k::NativeCoordination,
    pub port: &'a mut dyn CoordinationPort,
    pub inputs: &'a mut dyn NormalInputs,
    pub reporting: &'a mut dyn NormalReporter,
}
#[derive(PartialEq, Eq)]
enum NativeOutcome {
    Imported,
    RejectedReserve,
}
enum NormalState {
    Initial,
    Producers,
    InputReview,
    Compose,
    VerifierReserve,
    AwaitOperatorRework,
    ReplacementReserve,
    VerifierFinalizeAdmit,
    Review,
    Human,
    Finished,
}
impl NormalRun<'_> {
    fn report(&mut self, event: Material, pool: &mut WorkerPool) -> Result<()> {
        let unit = self.unit()?;
        self.reporting.material(event, unit.deadline())?;
        if event != Material::Contributing {
            while !self.reporting.flushed()? {
                for (_, state) in self.owner.poll_workers(pool, self.clock)? {
                    require(
                        state == WorkerPoll::Pending,
                        "team_controller_report_worker_changed",
                    )?;
                }
                unit.pause()?;
            }
        }
        Ok(())
    }
    fn unit(&self) -> Result<ControlUnit> {
        drop(self.owner.gate().lock_open()?);
        self.owner
            .unit_at(Instant::now() + Duration::from_secs(3), self.clock.now()?)
    }
    fn budget(unit: &ControlUnit) -> Result<k::EffectBudget> {
        k::EffectBudget::new(unit.deadline(), unit.stop().flag())
    }
    fn progress(&self, unit: &ControlUnit) -> Result<kt::Progress> {
        unit.check().inspect_err(|error| {
            #[cfg(test)]
            phase_diagnostic(
                unit.deadline(),
                "progress_unit_error",
                format_args!("reason={}", error.code()),
            );
            let _ = error;
        })?;
        self.engine
            .controller_projection(
                &kt::ProgressQuery {
                    contract: k::CONTRACT.into(),
                    authority_id: self.plan.coordination_authority_id.clone(),
                    batch_ref: self.plan.batch_ref.clone(),
                    now_unix_ms: self.clock.now()?,
                    max_age_ms: self.plan.limits.batch_ms,
                },
                &Self::budget(unit)?,
            )
            .map(|p| p.progress().clone())
            .map_err(|error| {
                #[cfg(test)]
                phase_diagnostic(
                    unit.deadline(),
                    "progress_projection_error",
                    format_args!("reason={:?}", error.reason),
                );
                let _ = error;
                crate::Error("team_controller_native_unknown")
            })
    }
    fn apply(&mut self, request: &k::Request, unit: &ControlUnit) -> Result<kt::MutationReport> {
        #[cfg(test)]
        let mut timing = super::measurement::Span::new(super::measurement::Metric::Apply, 0);
        unit.check()?;
        let result = self
            .port
            .apply(self.engine, &encode(request)?, &Self::budget(unit)?)
            .map_err(|error| {
                #[cfg(test)]
                eprintln!(
                    "T_NORMAL_APPLY reason={:?} remaining_ms={}",
                    error.reason,
                    unit.deadline()
                        .saturating_duration_since(Instant::now())
                        .as_millis()
                );
                let _ = error;
                crate::Error("team_controller_native_unknown")
            })?;
        #[cfg(test)]
        if result.receipt.outcome != kt::Outcome::Recorded {
            eprintln!(
                "T_NORMAL_APPLY outcome={:?} reason={:?}",
                result.receipt.outcome, result.receipt.reason
            );
        }
        Self::recorded(&result)?;
        #[cfg(test)]
        timing.finish(super::measurement::Status::Ok);
        Ok(result)
    }
    fn recorded(result: &kt::MutationReport) -> Result<()> {
        require(
            result.durability == kt::Durability::Committed
                && result.receipt.outcome == kt::Outcome::Recorded,
            "team_controller_native_unknown",
        )
    }
    fn control(&mut self, step: RunControl) -> Result<()> {
        #[cfg(test)]
        let mut timing = super::measurement::Span::new(
            super::measurement::Metric::ControlUnit,
            match step {
                RunControl::Bind => 0,
                RunControl::Declare(slot) => 1 + slot as u16,
                RunControl::Finalize(slot) => 5 + slot as u16,
            },
        );
        let unit = self.unit()?;
        self.inputs.current_plan(&self.plan, &unit)?;
        let revision = if step == RunControl::Bind {
            0
        } else {
            self.progress(&unit)?.revision
        };
        let request = self
            .inputs
            .control(step, self.engine, revision, self.clock.now()?, &unit)?;
        unit.check()?;
        require(
            match (&request.control, step) {
                (kt::Control::BindBatch(_), RunControl::Bind) => true,
                (kt::Control::DeclareSlot(p), RunControl::Declare(slot)) => {
                    p.caller == self.plan.roles[slot].caller
                }
                (kt::Control::FinalizeSlot(p), RunControl::Finalize(slot)) => {
                    p.caller == self.plan.roles[slot].caller
                }
                _ => false,
            },
            "team_controller_binding",
        )?;
        self.apply(&request, &unit)?;
        #[cfg(test)]
        timing.finish(super::measurement::Status::Ok);
        Ok(())
    }
    pub(super) fn operator(&mut self, gate: InputGate) -> Result<()> {
        #[cfg(test)]
        let mut unit_timing = Some(super::measurement::Span::new(
            super::measurement::Metric::ControlUnit,
            64 + (gate as u16) * 4,
        ));
        #[cfg(test)]
        let mut setup =
            super::measurement::Span::new(super::measurement::Metric::SemanticSetup, gate as u16);
        let mut unit = self.unit()?;
        #[cfg(test)]
        phase_diagnostic(
            unit.deadline(),
            "operator_start",
            format_args!("gate={gate:?}"),
        );
        self.inputs
            .current_plan(&self.plan, &unit)
            .inspect_err(|error| {
                #[cfg(test)]
                phase_diagnostic(
                    unit.deadline(),
                    "operator_plan_error",
                    format_args!("gate={gate:?} reason={}", error.code()),
                );
                let _ = error;
            })?;
        #[cfg(test)]
        phase_diagnostic(
            unit.deadline(),
            "operator_preprogress",
            format_args!("gate={gate:?}"),
        );
        let revision = self.progress(&unit)?.revision;
        let commands = self
            .inputs
            .operator(gate, self.engine, revision, self.clock.now()?, &unit)
            .inspect_err(|error| {
                #[cfg(test)]
                phase_diagnostic(
                    unit.deadline(),
                    "operator_input_error",
                    format_args!("gate={gate:?} reason={}", error.code()),
                );
                let _ = error;
            })?;
        #[cfg(test)]
        phase_diagnostic(
            unit.deadline(),
            "operator_input_return",
            format_args!("gate={gate:?}"),
        );
        require(
            !commands.is_empty()
                && commands.len()
                    <= if gate == InputGate::Contributions {
                        2
                    } else {
                        1
                    },
            "team_controller_review_required",
        )?;
        // Validate the ENTIRE frozen list before any semantic publication. Gate
        // setup and the first request remain on this original absolute unit.
        let mut keys = std::collections::BTreeSet::new();
        let mut identities = std::collections::BTreeSet::new();
        for (index, command) in commands.iter().enumerate() {
            unit.check()?;
            let (request, grant) = command.selected(gate)?;
            k::Request::decode(&encode(request)?)?;
            require(
                request.contract == k::CONTRACT
                    && request.authority_id == self.plan.coordination_authority_id
                    && grant.batch() == &self.plan.batch_ref
                    && request.expected_revision
                        == revision
                            .checked_add(2 * index as u64)
                            .ok_or(crate::Error("team_controller_overflow"))?
                    && (index == 0
                        || request.at_unix_ms == commands[0].selected(gate)?.0.at_unix_ms)
                    && keys.insert(request.request_id.clone()),
                "team_controller_binding",
            )?;
            if gate == InputGate::Contributions {
                let assignment = match &request.control {
                    kt::Control::Consume(p) => {
                        require(
                            self.plan.roles.iter().any(|role| {
                                role.purpose == Purpose::Contribute && role.caller == p.caller
                            }),
                            "team_controller_binding",
                        )?;
                        &p.caller.assignment_id
                    }
                    kt::Control::Exclude(p) => &p.assignment_id,
                    _ => return Err(crate::Error("team_controller_binding")),
                };
                require(
                    self.plan.roles.iter().any(|role| {
                        role.purpose == Purpose::Contribute
                            && &role.caller.assignment_id == assignment
                    }) && identities.insert(assignment.clone()),
                    "team_controller_binding",
                )?;
            }
        }
        for command in &commands {
            unit.check()?;
            let (request, grant) = command.selected(gate)?;
            // Default-deny capability/selection preview is still SETUP, on the
            // first unit. It cannot publish, refresh approval or alter r.at/CAS.
            self.engine
                .controller_semantic_context(request, grant, self.clock, &Self::budget(&unit)?)
                .map_err(|_| crate::Error("team_controller_review_required"))?;
        }
        self.owner.semantic_postcheck(&unit, self.clock.now()?)?;
        #[cfg(test)]
        {
            setup.finish(super::measurement::Status::Ok);
            drop(setup);
        }
        for (index, command) in commands.iter().enumerate() {
            if index != 0 {
                self.owner.semantic_postcheck(&unit, self.clock.now()?)?;
                #[cfg(test)]
                {
                    unit_timing = Some(super::measurement::Span::new(
                        super::measurement::Metric::ControlUnit,
                        64 + (gate as u16) * 4 + index as u16,
                    ));
                }
                let next = self.unit()?;
                self.owner.semantic_postcheck(&unit, self.clock.now()?)?;
                unit = next;
            }
            let (request, grant) = command.selected(gate)?;
            #[cfg(test)]
            let mut timing = super::measurement::Span::new(
                super::measurement::Metric::SemanticRequest,
                (gate as u16) * 4 + index as u16,
            );
            self.inputs.current_plan(&self.plan, &unit)?;
            self.owner.semantic_postcheck(&unit, self.clock.now()?)?;
            let result = self
                .port
                .service_current(
                    self.engine,
                    request,
                    grant,
                    self.clock,
                    &Self::budget(&unit)?,
                )
                .map_err(|error| {
                    #[cfg(test)]
                    phase_diagnostic(
                        unit.deadline(),
                        "operator_service_error",
                        format_args!("gate={gate:?} reason={:?}", error.reason),
                    );
                    let _ = error;
                    crate::Error("team_controller_review_required")
                })?;
            #[cfg(test)]
            phase_diagnostic(
                unit.deadline(),
                "operator_service_return",
                format_args!(
                    "gate={gate:?} durability={:?} outcome={:?} reason={:?}",
                    result.durability, result.receipt.outcome, result.receipt.reason
                ),
            );
            Self::recorded(&result)?;
            self.owner.semantic_postcheck(&unit, self.clock.now()?)?;
            #[cfg(test)]
            timing.finish(super::measurement::Status::Ok);
            #[cfg(test)]
            if let Some(mut measured) = unit_timing.take() {
                measured.finish(super::measurement::Status::Ok);
            }
        }
        Ok(())
    }
    pub(super) fn execute(mut self, ipc: UnixStream, monitor: Option<StopMonitor>) -> Result<()> {
        enroll_limits(&self.plan.limits)?;
        let mut pool = WorkerPool::new();
        let mut monitor = match monitor {
            Some(monitor) => monitor,
            None => StopMonitor::start(ipc, self.owner.gate().clone(), self.owner.deadline())?,
        };
        let mut completed = false;
        #[cfg(test)]
        let mut diagnostic_state = "start";
        let result: Result<()> = (|| {
            if self.owner.finalization_requested() {
                self.reporting
                    .bind_owned_scope(self.owner.report_scope()?)?;
            }
            self.reporting.start(
                self.owner.last_wall(),
                self.owner
                    .deadline()
                    .checked_sub(Duration::from_millis(self.plan.limits.batch_ms))
                    .ok_or(crate::Error("team_controller_deadline"))?,
                self.owner.handle().owner_generation.clone(),
                self.owner.gate().stop_flag().flag(),
            )?;
            let mut state = NormalState::Initial;
            loop {
                #[cfg(test)]
                {
                    diagnostic_state = match &state {
                        NormalState::Initial => "initial",
                        NormalState::Producers => "producers",
                        NormalState::InputReview => "input_review",
                        NormalState::Compose => "compose",
                        NormalState::VerifierReserve => "verifier_reserve",
                        NormalState::AwaitOperatorRework => "await_operator_rework",
                        NormalState::ReplacementReserve => "replacement_reserve",
                        NormalState::VerifierFinalizeAdmit => "verifier_finalize_admit",
                        NormalState::Review => "review",
                        NormalState::Human => "human",
                        NormalState::Finished => "finished",
                    };
                }
                self.unit()?;
                let slot = |purpose| {
                    self.plan
                        .roles
                        .iter()
                        .position(|r| r.purpose == purpose)
                        .ok_or(crate::Error("team_controller_binding"))
                };
                let composer = slot(Purpose::Compose)?;
                let verifier = slot(Purpose::Verify)?;
                state = match state {
                    NormalState::Initial => {
                        self.control(RunControl::Bind)?;
                        for slot in 0..4 {
                            self.control(RunControl::Declare(slot))?;
                        }
                        require(
                            self.single(composer, kt::PilotOperation::Reserve, &mut pool)?
                                == NativeOutcome::Imported,
                            "team_controller_review_required",
                        )?;
                        NormalState::Producers
                    }
                    NormalState::Producers => {
                        self.report(Material::ComposerReserved, &mut pool)?;
                        let contributors: Vec<_> = self
                            .plan
                            .roles
                            .iter()
                            .enumerate()
                            .filter(|(_, r)| r.purpose == Purpose::Contribute)
                            .map(|(slot, _)| slot)
                            .collect();
                        require(contributors.len() == 2, "team_controller_binding")?;
                        for slot in &contributors {
                            require(
                                self.single(*slot, kt::PilotOperation::Reserve, &mut pool)?
                                    == NativeOutcome::Imported,
                                "team_controller_review_required",
                            )?;
                        }
                        let mut pending = vec![];
                        let mut barriers = vec![];
                        for slot in contributors {
                            let (child, barrier) =
                                self.launch(slot, kt::PilotOperation::Admit, &mut pool, true)?;
                            pending.push(child);
                            if let Some(barrier) = barrier {
                                barriers.push(barrier);
                            }
                        }
                        release_barriers(&mut barriers, &self.unit()?)?;
                        #[cfg(test)]
            std::fs::write(
                self.journal.root().join("normal-overlap"),
                b"both original owned contributor children reached readiness before release",
            )?;
                        self.report(Material::Contributing, &mut pool)?;
                        self.collect(&mut pool, pending, true, &mut barriers)?;
                        NormalState::InputReview
                    }
                    NormalState::InputReview => {
                        self.report(Material::InputReview, &mut pool)?;
                        self.operator(InputGate::Contributions)?;
                        NormalState::Compose
                    }
                    NormalState::Compose => {
                        self.control(RunControl::Finalize(composer))?;
                        self.report(Material::Compose, &mut pool)?;
                        self.single(composer, kt::PilotOperation::Admit, &mut pool)?;
                        NormalState::VerifierReserve
                    }
                    NormalState::VerifierReserve => {
                        if self.single(verifier, kt::PilotOperation::Reserve, &mut pool)?
                            == NativeOutcome::RejectedReserve
                        {
                            NormalState::AwaitOperatorRework
                        } else {
                            NormalState::VerifierFinalizeAdmit
                        }
                    }
                    NormalState::AwaitOperatorRework => {
                        self.await_rework(&mut pool, &mut monitor)?;
                        NormalState::ReplacementReserve
                    }
                    NormalState::ReplacementReserve => {
                        require(
                            self.single(verifier, kt::PilotOperation::Reserve, &mut pool)?
                                == NativeOutcome::Imported,
                            "team_controller_review_required",
                        )?;
                        NormalState::VerifierFinalizeAdmit
                    }
                    NormalState::VerifierFinalizeAdmit => {
                        self.control(RunControl::Finalize(verifier))?;
                        self.report(Material::Verifier, &mut pool)?;
                        self.single(verifier, kt::PilotOperation::Admit, &mut pool)?;
                        NormalState::Review
                    }
                    NormalState::Review => {
                        self.operator(InputGate::IndependentReview)?;
                        NormalState::Human
                    }
                    NormalState::Human => {
                        self.operator(InputGate::HumanDecision)?;
                        NormalState::Finished
                    }
                    NormalState::Finished => break,
                };
            }
            #[cfg(test)]
            {
                diagnostic_state = "terminal_checkpoint";
            }
            let unit = self.unit()?;
            let (decision, checkpoint) = import_checkpoint_with_state(
                self.journal,
                self.engine,
                "normal-semantic-terminal".into(),
                self.clock.now()?,
                &unit,
            )?;
            require(
                decision.durability == types::Durability::Committed
                    && checkpoint.phase == types::Phase::Completed,
                "team_controller_terminal_proof_required",
            )?;
            // This records a confirmed semantic commit, not delivery success.
            // No later report/IPC error may authorize native stop cleanup.
            completed = true;
            #[cfg(test)]
            super::measurement::event(
                super::measurement::Metric::SemanticCompleted,
                super::measurement::Status::Ok,
            );
            #[cfg(test)]
            std::fs::write(
                self.journal.root().join("normal-confirmed-completion.json"),
                encode(&checkpoint)?,
            )?;
            #[cfg(test)]
            {
                diagnostic_state = "terminal_report";
            }
            #[cfg(test)]
            let mut terminal =
                super::measurement::Span::new(super::measurement::Metric::TerminalReport, 0);
            self.report(Material::Terminal, &mut pool)?;
            #[cfg(test)]
            terminal.finish(super::measurement::Status::Ok);
            Ok(())
        })();
        #[cfg(test)]
        if let Err(error) = &result
            && super::publication::experiment().is_ok_and(|e| e.timing)
        {
            eprintln!(
                "T_NORMAL_RUN_ERROR pid={} state={diagnostic_state} reason={} owner_remaining_ms={}",
                std::process::id(),
                error.code(),
                self.owner
                    .deadline()
                    .saturating_duration_since(Instant::now())
                    .as_millis()
            );
        }
        if result.is_err() {
            let deadline = self
                .unit()
                .map(|unit| unit.deadline())
                .unwrap_or_else(|_| Instant::now());
            let _ = self.reporting.material(Material::Unknown, deadline);
        }
        self.owner.stop();
        pool.begin_stop();
        self.reporting.request_stop();
        monitor.request_stop();
        // Owned cleanup is independent of whether the terminal report enqueued.
        let cleanup_result = if completed {
            // Completion is already proof-published. Resource cleanup must not
            // turn successful orchestration into a native cancellation outcome.
            Ok(None)
        } else {
            self.cleanup(&mut pool, &mut monitor).map(Some)
        };
        #[cfg(test)]
        let join_started = Instant::now();
        let join_deadline = cleanup_result
            .as_ref()
            .ok()
            .and_then(|r| r.as_ref())
            .map_or_else(
                || Instant::now() + Duration::from_secs(2),
                |r| r.join_deadline,
            );
        #[cfg(test)]
        let mut joining =
            super::measurement::Span::new(super::measurement::Metric::ResourceJoin, 0);
        let joined = cleanup::join_owned(
            &mut pool,
            &mut (&mut *self.reporting, &mut monitor),
            join_deadline,
        );
        #[cfg(test)]
        {
            joining.finish(if joined {
                super::measurement::Status::Ok
            } else {
                super::measurement::Status::Unknown
            });
            drop(joining);
        }
        #[cfg(test)]
        if !self.journal.root().join("normal-cleanup.json").exists() {
            std::fs::write(
                self.journal.root().join("normal-cleanup.json"),
                encode(
                    &serde_json::json!({"ledger_calls":0,"unknown":cleanup_result.is_err(),"setup_error":cleanup_result.as_ref().err().map(|e|e.code()),"completed":completed,"post_completion_error":if completed {result.as_ref().err().map(|e|e.code())} else {None},"joined":joined,"resource_join_ms":join_started.elapsed().as_millis()}),
                )?,
            )?;
        }
        require(joined, "team_controller_stop_unconfirmed")?;
        if self.owner.finalization_requested() {
            let reporter = self.reporting.close_joined_scope()?;
            self.owner
                .finish_resources(pool, monitor, reporter, join_deadline)?;
        }
        result.and(cleanup_result.and_then(|native| {
            require(
                native.is_none_or(|r| r.joined && !r.unknown),
                "team_controller_stop_unconfirmed",
            )
        }))
    }
    fn cleanup(
        &mut self,
        pool: &mut WorkerPool,
        monitor: &mut StopMonitor,
    ) -> Result<cleanup::CleanupResult> {
        #[cfg(test)]
        let mut timing =
            super::measurement::Span::new(super::measurement::Metric::NativeCleanup, 0);
        let started = Instant::now();
        let driver_deadline = self.owner.deadline().min(started + cleanup_bound());
        require(
            driver_deadline.saturating_duration_since(started) >= cleanup_bound(),
            "team_controller_cleanup_budget",
        )?;
        let unit = ControlUnit::new(
            driver_deadline.min(started + Duration::from_secs(3)),
            SharedStop::new(),
        )?;
        let now = self.clock.now()?;
        self.inputs.current_plan(&self.plan, &unit)?;
        let (authority, deadline) = self.inputs.cancellation_scope(now, &unit)?;
        unit.check()?;
        let mut assets = Vec::new();
        for slot in 0..4 {
            assets.push(self.inputs.effect(
                slot,
                kt::PilotOperation::Cancel,
                self.engine,
                now,
                &unit,
            )?);
        }
        let selected = assets
            .iter()
            .map(|a| {
                SelectedWorker::select(
                    a.executable.try_clone()?,
                    a.source.clone(),
                    a.build.clone(),
                    MIB,
                )
            })
            .collect::<Result<Vec<_>>>()?;
        unit.check()?;
        let mut lanes = (&mut *self.reporting, monitor);
        let mut cleanup = cleanup::NativeCleanup::active_at(
            self.journal,
            self.engine,
            self.owner,
            self.clock,
            (
                cleanup::CleanupSelection {
                    historical_handle: self.owner.handle(),
                    cancellation_authority_ref: authority,
                    deadline_unix_ms: deadline,
                    selected: std::array::from_fn(|i| &selected[i]),
                    readers: std::array::from_fn(|i| assets[i].reader.as_ref()),
                    cancellations: std::array::from_fn(|i| assets[i].request.clone()),
                    journal_port: self.port,
                },
                unit.deadline(),
            ),
            pool,
            Some(&mut lanes),
        )?;
        let result = cleanup::run_with_reporting(
            self.owner.gate(),
            &mut cleanup,
            pool,
            &mut lanes,
            driver_deadline,
        );
        #[cfg(test)]
        timing.finish(if result.unknown {
            super::measurement::Status::Unknown
        } else {
            super::measurement::Status::Ok
        });
        #[cfg(test)]
        std::fs::write(
            self.journal.root().join("normal-cleanup.json"),
            encode(
                &serde_json::json!({"ledger_calls":result.ledger.len(),"ledger":result.ledger.iter().map(|c|format!("{c:?}")).collect::<Vec<_>>(),"unknown":result.unknown,"joined":result.joined,"elapsed_ms":started.elapsed().as_millis()}),
            )?,
        )?;
        Ok(result)
    }
    fn await_rework(&mut self, pool: &mut WorkerPool, monitor: &mut StopMonitor) -> Result<()> {
        require(pool.is_empty(), "team_controller_selection_busy")?;
        self.report(Material::AwaitOperatorRework, pool)?;
        let unit = self.unit()?;
        let checkpoint = {
            let guard = unit.guard(self.journal.root())?;
            self.journal
                .load_with_unit(&guard, &unit)?
                .latest
                .ok_or(crate::Error("team_controller_owner_unavailable"))?
        };
        let checkpoint_ref = reference(Domain::Checkpoint, &checkpoint)?;
        monitor.needs_operator(&checkpoint_ref, &unit)?;
        let action = loop {
            let unit = self.unit()?;
            if let Some(action) = monitor.take_action()? {
                break action;
            }
            unit.pause()?;
        };
        let hex = |bytes: &[u8]| bytes.iter().map(|b| format!("{b:02x}")).collect::<String>();
        require(
            hex(&action.checkpoint) == checkpoint_ref.sha256,
            "team_controller_selection_binding",
        )?;
        let unit = self.unit()?;
        self.inputs.current_plan(&self.plan, &unit)?;
        let request = self.inputs.linked_selection(&self.plan, &unit)?;
        let edge = self
            .journal
            .selection_for_scope(&checkpoint.plan_ref, &request.scope)?;
        require(
            hex(&action.lineage) == edge.commitment(),
            "team_controller_selection_unauthorized",
        )?;
        #[cfg(test)]
        let _held_dispatch = if self.inputs.controlled_selection_fault() == 30 {
            Some(self.owner.gate().operation()?)
        } else {
            None
        };
        #[cfg(test)]
        if self.inputs.controlled_selection_fault() == 31 {
            self.owner.stop();
        }
        let (active, quiescence) = self.owner.active_selection(pool)?;
        let confirmed = super::selection::switch_plan_active(
            active,
            &quiescence,
            &checkpoint_ref,
            self.journal,
            self.engine,
            request,
            self.clock,
            self.port,
            &crate::storage::SystemEvidenceIo,
        )?;
        {
            let _open = self.owner.gate().lock_open()?;
            self.plan = confirmed.consume();
        }
        drop(quiescence);
        self.inputs.current_plan(&self.plan, &self.unit()?)?;
        Ok(())
    }
}

#[cfg(test)]
type ControlledBarrier = ControlledReadiness;
#[cfg(not(test))]
struct ControlledBarrier;
fn controlled_barrier(
    input: WorkerInput,
    overlap: bool,
) -> Result<(WorkerInput, Option<ControlledBarrier>)> {
    #[cfg(test)]
    if overlap {
        let (input, barrier) = input.controlled_barrier()?;
        return Ok((input, Some(barrier)));
    }
    let _ = overlap;
    Ok((input, None))
}
fn release_barriers(barriers: &mut [ControlledBarrier], unit: &ControlUnit) -> Result<()> {
    #[cfg(test)]
    {
        for barrier in barriers.iter_mut() {
            while !barrier.poll(unit)? {
                unit.pause()?;
            }
        }
        if let Some(first) = barriers.first_mut() {
            first.release()?;
        }
    }
    let _ = (barriers, unit);
    Ok(())
}
fn release_siblings(barriers: &mut [ControlledBarrier]) -> Result<()> {
    #[cfg(test)]
    for barrier in barriers.iter_mut().skip(1) {
        barrier.release()?;
    }
    let _ = barriers;
    Ok(())
}
