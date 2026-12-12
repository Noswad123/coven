//! Executable finite cleanup schedule. Stop publication cannot hold the gate open.
use super::{budget::*, host::ExecutionGate, worker::WorkerPool, *};
use super::{
    effect,
    host::Clock,
    journal::Journal,
    types::*,
    worker::{OwnedWorker, SelectedWorker, WorkerPoll},
};
use crate::{
    coordination::native::{self as k, EffectBudget, NativeCoordination},
    native_profile::{ProofSelector, VerifiedNativeEvidence},
};
use std::time::{Duration, Instant};

struct CleanupSlot {
    prepared: Option<(String, ExactRef)>,
    permit: Option<effect::EffectPermit>,
    evidence: Option<VerifiedNativeEvidence>,
    profile: Option<ExactRef>,
    original_admit: Option<serde_json::Value>,
    original_cancel: serde_json::Value,
    // A claimed cancel is permanently lookup-only, even if lookup is not_found.
    claimed: bool,
    terminal: bool,
}
pub(super) struct NativeCleanup<'a> {
    journal: &'a Journal,
    engine: &'a mut NativeCoordination,
    scope: CleanupScope,
    clock: &'a Clock,
    selected: [&'a SelectedWorker; 4],
    readers: [&'a effect::ReaderDeadline; 4],
    slots: [CleanupSlot; 4],
    // A fresh explicit cleanup owns this lock; active cleanup instead borrows
    // the original live owner's retained lock through the caller's scope.
    _batch_lock: Option<std::fs::File>,
    _active_owner: Option<&'a effect::LiveOwner>,
    deadline: Instant,
    initial_deadline: Instant,
    journal_port: &'a mut dyn effect::CoordinationPort,
}
pub(super) struct CleanupSelection<'a> {
    pub historical_handle: &'a Handle,
    pub cancellation_authority_ref: ExactRef,
    pub deadline_unix_ms: u64,
    pub selected: [&'a SelectedWorker; 4],
    pub readers: [&'a effect::ReaderDeadline; 4],
    pub cancellations: [serde_json::Value; 4],
    pub journal_port: &'a mut dyn effect::CoordinationPort,
}
impl<'a> NativeCleanup<'a> {
    pub(super) fn new(
        journal: &'a Journal,
        engine: &'a mut NativeCoordination,
        gate: &ExecutionGate,
        clock: &'a Clock,
        selection: CleanupSelection<'a>,
        workers: &mut WorkerPool,
        reporting: Option<&mut dyn OwnedReportLane>,
    ) -> Result<Self> {
        gate.close();
        workers.begin_stop();
        if let Some(lane) = reporting {
            lane.request_stop();
        }
        Self::build(
            journal,
            engine,
            clock,
            selection,
            Some(journal.batch_lock()?),
            None,
            Instant::now() + Duration::from_secs(3),
        )
    }
    pub(super) fn active(
        journal: &'a Journal,
        engine: &'a mut NativeCoordination,
        owner: &'a effect::LiveOwner,
        clock: &'a Clock,
        selection: CleanupSelection<'a>,
        workers: &mut WorkerPool,
        reporting: Option<&mut dyn OwnedReportLane>,
    ) -> Result<Self> {
        Self::active_at(
            journal,
            engine,
            owner,
            clock,
            (selection, Instant::now() + Duration::from_secs(3)),
            workers,
            reporting,
        )
    }
    pub(super) fn active_at(
        journal: &'a Journal,
        engine: &'a mut NativeCoordination,
        owner: &'a effect::LiveOwner,
        clock: &'a Clock,
        selection: (CleanupSelection<'a>, Instant),
        workers: &mut WorkerPool,
        reporting: Option<&mut dyn OwnedReportLane>,
    ) -> Result<Self> {
        let (selection, initial_deadline) = selection;
        owner.stop();
        workers.begin_stop();
        if let Some(lane) = reporting {
            lane.request_stop();
        }
        require(
            owner.handle() == selection.historical_handle,
            "team_controller_binding",
        )?;
        require(
            owner.deadline().saturating_duration_since(Instant::now()) >= cleanup_bound(),
            "team_controller_cleanup_budget",
        )?;
        Self::build(
            journal,
            engine,
            clock,
            selection,
            None,
            Some(owner),
            initial_deadline.min(owner.deadline()),
        )
    }
    fn build(
        journal: &'a Journal,
        engine: &'a mut NativeCoordination,
        clock: &'a Clock,
        selection: CleanupSelection<'a>,
        batch_lock: Option<std::fs::File>,
        active_owner: Option<&'a effect::LiveOwner>,
        initial_deadline: Instant,
    ) -> Result<Self> {
        let unit = ControlUnit::new(initial_deadline, SharedStop::new())?;
        let issued = Instant::now();
        let now = clock.now()?;
        require(
            selection.deadline_unix_ms.saturating_sub(now) >= cleanup_bound().as_millis() as u64
                && selection.deadline_unix_ms.saturating_sub(now) <= 240000,
            "team_controller_cleanup_scope",
        )?;
        let mut deadline = issued + Duration::from_millis(selection.deadline_unix_ms - now);
        if let Some(owner) = active_owner {
            deadline = deadline.min(owner.deadline());
        }
        let guard = unit.guard(journal.root())?;
        let c = journal
            .load_with_unit(&guard, &unit)?
            .latest
            .ok_or(crate::Error("team_controller_authority_unknown"))?;
        let handle_ref = reference(Domain::Handle, selection.historical_handle)?;
        require(c.phase != Phase::Completed, "team_controller_completed")?;
        require(
            c.handle_ref.as_ref() == Some(&handle_ref) && c.owner_ref.is_some(),
            "team_controller_binding",
        )?;
        let plan = journal.plan(&c.plan_ref)?;
        enroll_limits(&plan.limits)?;
        let scope_deadline = if active_owner.is_some() {
            selection.deadline_unix_ms.min(c.deadline_unix_ms)
        } else {
            selection.deadline_unix_ms
        };
        require(
            scope_deadline.saturating_sub(now) >= cleanup_bound().as_millis() as u64,
            "team_controller_cleanup_budget",
        )?;
        deadline = deadline.min(issued + Duration::from_millis(scope_deadline - now));
        let scope = CleanupScope {
            handle_ref,
            batch_ref: plan.batch_ref.clone(),
            generation: n::raw_sha256(&super::host::random()?),
            cancellation_authority_ref: selection.cancellation_authority_ref,
            issued_at_unix_ms: now,
            deadline_unix_ms: scope_deadline,
        };
        unit.check()?;
        Ok(Self {
            journal,
            engine,
            scope,
            clock,
            selected: selection.selected,
            readers: selection.readers,
            slots: selection.cancellations.map(|original_cancel| CleanupSlot {
                prepared: None,
                permit: None,
                evidence: None,
                profile: None,
                original_admit: None,
                original_cancel,
                claimed: false,
                terminal: false,
            }),
            _batch_lock: batch_lock,
            _active_owner: active_owner,
            deadline,
            initial_deadline,
            journal_port: selection.journal_port,
        })
    }
    fn budget(unit: &ControlUnit) -> Result<EffectBudget> {
        EffectBudget::new(unit.deadline(), unit.stop().flag())
    }
    fn progress(&self, unit: &ControlUnit) -> Result<k::types::Progress> {
        let guard = unit.guard(self.journal.root())?;
        let c = self
            .journal
            .load_with_unit(&guard, unit)?
            .latest
            .ok_or(crate::Error("team_controller_authority_unknown"))?;
        let plan = self.journal.plan(&c.plan_ref)?;
        let q = k::types::ProgressQuery {
            contract: k::CONTRACT.into(),
            authority_id: plan.coordination_authority_id.clone(),
            batch_ref: plan.batch_ref.clone(),
            now_unix_ms: self.clock.now()?,
            max_age_ms: plan.limits.batch_ms,
        };
        let p = k::progress_with_guard(
            self.journal.root(),
            &encode(&q)?,
            &guard,
            self.engine.caller(),
        )
        .map_err(|_| crate::Error("team_controller_native_unknown"))?;
        unit.check()?;
        Ok(p)
    }
    fn checkpoint(&self, unit: &ControlUnit) -> Result<Checkpoint> {
        let guard = unit.guard(self.journal.root())?;
        self.journal
            .load_with_unit(&guard, unit)?
            .latest
            .ok_or(crate::Error("team_controller_authority_unknown"))
    }
    fn header(
        &self,
        slot: usize,
        operation: &str,
        profile: ExactRef,
        unit: &ControlUnit,
    ) -> Result<k::types::ImportHeader> {
        let c = self.checkpoint(unit)?;
        let role = &c.roles[slot];
        Ok(k::types::ImportHeader {
            contract: k::CONTRACT.into(),
            authority_id: role.caller.authority_id.clone(),
            request_id: format!("cleanup-{operation}-{slot}-{}", self.scope.generation),
            expected_revision: self.progress(unit)?.revision,
            at_unix_ms: self.clock.now()?,
            caller: role.caller.clone(),
            assignment_revision: role.assignment_revision,
            source_manifest_ref: role
                .selection
                .as_ref()
                .map(|s| s.source_manifest_ref.clone()),
            profile_ref: profile,
        })
    }
    fn verify(
        &mut self,
        slot: usize,
        operation: &str,
        profile: ExactRef,
        selector: serde_json::Value,
        unit: &ControlUnit,
    ) -> Result<(k::types::ImportHeader, VerifiedNativeEvidence)> {
        let header = self.header(slot, operation, profile, unit)?;
        #[cfg(test)]
        self.journal_port
            .select_native_read(self.engine, &header, &Self::budget(unit)?)
            .map_err(|_| crate::Error("team_controller_native_unknown"))?;
        // No WorkspaceGuard survives into this actual NativeVerifier call.
        let evidence = self
            .engine
            .controller_verify_native(
                &header,
                ProofSelector::decode(&encode(&selector)?)?,
                &Self::budget(unit)?,
            )
            .map_err(|error| {
                #[cfg(test)]
                eprintln!("T_CLEANUP_VERIFY slot={slot} reason={:?}", error.reason);
                let _ = error;
                crate::Error("team_controller_native_unknown")
            })?;
        Ok((header, evidence))
    }
    fn import(
        &mut self,
        header: k::types::ImportHeader,
        evidence: &VerifiedNativeEvidence,
        unit: &ControlUnit,
    ) -> Result<()> {
        let report = self
            .journal_port
            .import(self.engine, header, evidence, &Self::budget(unit)?)
            .map_err(|error| {
                #[cfg(test)]
                eprintln!("T_CLEANUP_IMPORT reason={:?}", error.reason);
                let _ = error;
                crate::Error("team_controller_native_unknown")
            })?;
        #[cfg(test)]
        if report.receipt.outcome != k::types::Outcome::Recorded {
            eprintln!(
                "T_CLEANUP_IMPORT outcome={:?} reason={:?}",
                report.receipt.outcome, report.receipt.reason
            );
        }
        require(
            report.durability == k::types::Durability::Committed
                && report.receipt.outcome == k::types::Outcome::Recorded,
            "team_controller_native_unknown",
        )
    }
    fn lookup(&mut self, slot: usize, admit: bool, unit: &ControlUnit) -> Result<()> {
        let c = self.checkpoint(unit)?;
        let role = &c.roles[slot];
        self.slots[slot].claimed |= role
            .operations
            .cancel
            .as_ref()
            .is_some_and(|op| op.claim_ref.is_some());
        let op = if admit {
            &role.operations.admit
        } else {
            &role.operations.reserve
        };
        let Some(op) = op else {
            return Ok(());
        };
        let (request, profile) = self
            .engine
            .controller_original_request(&op.prepared_ref, &Self::budget(unit)?)
            .map_err(|_| crate::Error("team_controller_native_unknown"))?;
        if admit {
            self.slots[slot].original_admit = Some(request.clone());
        }
        self.slots[slot].profile = Some(profile.clone());
        let (header, evidence) = self.verify(
            slot,
            if admit {
                "admit-lookup"
            } else {
                "reserve-lookup"
            },
            profile,
            serde_json::json!({"kind":"receipt","request":request}),
            unit,
        )?;
        // not_found/lost ACK never clears an Op or permits a new native key.
        self.import(header, &evidence, unit)
    }
}
impl CleanupPort for NativeCleanup<'_> {
    fn deadline(&self) -> Option<Instant> {
        Some(self.deadline)
    }
    fn initial_deadline(&self) -> Option<Instant> {
        Some(self.initial_deadline)
    }
    fn call(&mut self, call: CleanupCall, unit: &ControlUnit) -> Result<()> {
        unit.check()?;
        require(
            unit.deadline() <= self.deadline,
            "team_controller_cleanup_budget",
        )?;
        for reader in self.readers {
            reader.enroll(unit)?;
        }
        let now = self.clock.now()?;
        require(
            self.scope.issued_at_unix_ms <= now && now < self.scope.deadline_unix_ms,
            "team_controller_cleanup_scope",
        )?;
        match call {
            CleanupCall::StopAndScope => {
                let progress = self.progress(unit)?;
                let proof = self
                    .engine
                    .controller_projection(
                        &k::types::ProgressQuery {
                            contract: k::CONTRACT.into(),
                            authority_id: progress.authority_id.clone(),
                            batch_ref: progress.batch_ref.clone(),
                            now_unix_ms: now,
                            max_age_ms: 240000,
                        },
                        &Self::budget(unit)?,
                    )
                    .map_err(|_| crate::Error("team_controller_native_unknown"))?;
                let checkpoint = self.checkpoint(unit)?;
                for (slot, row) in self.slots.iter_mut().zip(&progress.rows) {
                    let unused = checkpoint
                        .roles
                        .iter()
                        .find(|r| r.caller == row.caller)
                        .is_some_and(|role| {
                            proof.unprepared(&role.caller)
                                && role.operations.reserve.is_none()
                                && role.operations.admit.is_none()
                        });
                    slot.terminal =
                        proof.terminal(&row.caller) || proof.no_execution(&row.caller) || unused;
                }
                effect::publish_scope(self.journal, self.engine, &self.scope, now, unit)?;
            }
            CleanupCall::ReserveLookup(i) => {
                if !self.slots[i].terminal {
                    self.lookup(i, false, unit)?;
                }
            }
            CleanupCall::AdmitLookup(i) => {
                if !self.slots[i].terminal {
                    self.lookup(i, true, unit)?;
                }
            }
            CleanupCall::CancelPrepare(i) => {
                if self.slots[i].terminal {
                    return Ok(());
                }
                let c = self.checkpoint(unit)?;
                let role = &c.roles[i];
                self.slots[i].claimed |= role
                    .operations
                    .cancel
                    .as_ref()
                    .is_some_and(|op| op.claim_ref.is_some());
                if self.slots[i].claimed {
                    return Ok(());
                }
                let plan = self.journal.plan(&c.plan_ref)?;
                // Original-key imports may have discovered authoritative
                // completion since StopAndScope. Do not prepare a late cancel.
                let proof = self
                    .engine
                    .controller_projection(
                        &k::types::ProgressQuery {
                            contract: k::CONTRACT.into(),
                            authority_id: plan.coordination_authority_id.clone(),
                            batch_ref: plan.batch_ref.clone(),
                            now_unix_ms: now,
                            max_age_ms: plan.limits.batch_ms,
                        },
                        &Self::budget(unit)?,
                    )
                    .map_err(|_| crate::Error("team_controller_native_unknown"))?;
                if proof.terminal(&role.caller) || proof.no_execution(&role.caller) {
                    self.slots[i].terminal = true;
                    return Ok(());
                }
                let request = &self.slots[i].original_cancel;
                require(
                    request["request_id"] == plan.roles[i].keys.cancel
                        && request["caller"] == serde_json::json!(role.caller),
                    "team_controller_binding",
                )?;
                let digest = crate::coordination::codec::structured_hash("cancel", request)?;
                let key = format!("cancel-prepare-{i}-{}", self.scope.generation);
                let prepare = k::Request {
                    contract: k::CONTRACT.into(),
                    authority_id: role.caller.authority_id.clone(),
                    request_id: key.clone(),
                    expected_revision: self.progress(unit)?.revision,
                    at_unix_ms: now,
                    control: k::types::Control::PrepareEffect(k::types::PrepareEffect {
                        caller: role.caller.clone(),
                        assignment_revision: role.assignment_revision,
                        operation: k::types::PilotOperation::Cancel,
                        request_ref: ExactRef {
                            id: plan.roles[i].keys.cancel.clone(),
                            sha256: digest.clone(),
                        },
                        request_sha256: digest,
                    }),
                };
                let report = self
                    .journal_port
                    .apply(self.engine, &encode(&prepare)?, &Self::budget(unit)?)
                    .map_err(|_| crate::Error("team_controller_native_unknown"))?;
                require(
                    report.durability == k::types::Durability::Committed
                        && report.receipt.outcome == k::types::Outcome::Recorded,
                    "team_controller_native_unknown",
                )?;
                self.slots[i].prepared = Some((
                    key,
                    report
                        .receipt
                        .record_ref
                        .ok_or(crate::Error("team_controller_native_unknown"))?,
                ));
            }
            CleanupCall::CancelClaim(i) => {
                if self.slots[i].terminal {
                    return Ok(());
                }
                if self.slots[i].claimed {
                    return Ok(());
                }
                let (key, prepared) = self.slots[i]
                    .prepared
                    .as_ref()
                    .ok_or(crate::Error("team_controller_native_unknown"))?;
                let budget = Self::budget(unit)?;
                let current = self
                    .engine
                    .controller_current_effect(key, prepared, now, &budget)
                    .map_err(|_| crate::Error("team_controller_native_unknown"))?;
                self.slots[i].profile = Some(serde_json::from_value(
                    current.profile().profile_ref().clone(),
                )?);
                self.slots[i].permit =
                    effect::claim_cancel(self.journal, &current, &self.scope, now, unit)?;
                self.slots[i].claimed = true;
            }
            CleanupCall::CancelInvoke(i) => {
                let Some(permit) = self.slots[i].permit.take() else {
                    return Ok(());
                };
                let (key, prepared) = self.slots[i]
                    .prepared
                    .as_ref()
                    .ok_or(crate::Error("team_controller_native_unknown"))?;
                let input = effect::freeze_input(&permit, self.journal.root())?;
                let current = self
                    .engine
                    .controller_current_effect(
                        key,
                        prepared,
                        self.clock.now()?,
                        &Self::budget(unit)?,
                    )
                    .map_err(|_| crate::Error("team_controller_native_unknown"))?;
                let mut child: OwnedWorker = effect::invoke_cancel(
                    permit,
                    &current,
                    self.selected[i],
                    input,
                    &effect::CancelContext {
                        scope: &self.scope,
                        reader: effect::QualifiedReader::selected(
                            current.profile(),
                            self.readers[i],
                        )?,
                        unit,
                        clock: self.clock,
                    },
                )?;
                loop {
                    match child.poll(unit)? {
                        WorkerPoll::Pending => unit.pause()?,
                        WorkerPoll::Acknowledged => break,
                        WorkerPoll::Unknown => {
                            return Err(crate::Error("team_controller_native_unknown"));
                        }
                    }
                }
            }
            CleanupCall::CancelImport(i) => {
                if self.slots[i].terminal {
                    return Ok(());
                }
                let c = self.checkpoint(unit)?;
                if let Some(op) = &c.roles[i].operations.cancel {
                    let (original, profile) = self
                        .engine
                        .controller_original_request(&op.prepared_ref, &Self::budget(unit)?)
                        .map_err(|_| crate::Error("team_controller_native_unknown"))?;
                    require(
                        original["request_id"] == op.request_id
                            && crate::coordination::codec::structured_hash("cancel", &original)?
                                == op.request_sha256,
                        "team_controller_binding",
                    )?;
                    self.slots[i].original_cancel = original;
                    self.slots[i].profile = Some(profile);
                }
                let profile = self.slots[i]
                    .profile
                    .clone()
                    .ok_or(crate::Error("team_controller_native_unknown"))?;
                let (header, evidence) = self.verify(
                    i,
                    "cancel-import",
                    profile,
                    serde_json::json!({"kind":"receipt","request":self.slots[i].original_cancel}),
                    unit,
                )?;
                self.import(header, &evidence, unit)?;
            }
            CleanupCall::Inspect(i) => {
                if self.slots[i].terminal {
                    return Ok(());
                }
                let c = self.checkpoint(unit)?;
                let role = &c.roles[i];
                let reservation = role
                    .reservation_ref
                    .as_ref()
                    .ok_or(crate::Error("team_controller_native_unknown"))?;
                let profile = self.slots[i]
                    .profile
                    .clone()
                    .ok_or(crate::Error("team_controller_native_unknown"))?;
                let (_, evidence) = self.verify(i, "inspect", profile, serde_json::json!({"kind":"observation","selector":{"contract":crate::coordination::codec::CONTRACT,"caller":role.caller,"reservation_ref":reservation}}), unit)?;
                self.slots[i].evidence = Some(evidence);
            }
            CleanupCall::ObservationImport(i) => {
                if self.slots[i].terminal {
                    return Ok(());
                }
                let evidence = self.slots[i]
                    .evidence
                    .take()
                    .ok_or(crate::Error("team_controller_native_unknown"))?;
                let profile = self.slots[i]
                    .profile
                    .clone()
                    .ok_or(crate::Error("team_controller_native_unknown"))?;
                let header = self.header(i, "observation-import", profile, unit)?;
                self.import(header, &evidence, unit)?;
            }
            CleanupCall::Checkpoint(i) => {
                effect::import_checkpoint(
                    self.journal,
                    self.engine,
                    format!("cleanup-checkpoint-{i}-{}", self.scope.generation),
                    now,
                    unit,
                )?;
            }
            CleanupCall::FinalPublication => {
                effect::import_checkpoint(
                    self.journal,
                    self.engine,
                    format!("cleanup-final-{}", self.scope.generation),
                    now,
                    unit,
                )?;
                require(
                    self.checkpoint(unit)?.phase == Phase::Stopped,
                    "team_controller_native_unknown",
                )?;
            }
            CleanupCall::GlobalEvidenceWait | CleanupCall::ConcurrentOwnedJoin => {
                return Err(crate::Error("team_controller_cleanup_schedule"));
            }
        }
        unit.check()
    }
}

/// Reconcile is a distinct read/import-only API, not the cleanup dispatcher.
/// There is no path from this function to prepare, claim, invoke or cancellation.
pub(super) fn reconcile(
    journal: &Journal,
    engine: &mut NativeCoordination,
    reads: Vec<(k::types::ImportHeader, ProofSelector)>,
    readers: [&effect::ReaderDeadline; 4],
    port: &mut dyn effect::CoordinationPort,
    unit: &ControlUnit,
) -> Result<()> {
    require(reads.len() <= 12, "team_controller_reconcile_limit")?;
    for reader in readers {
        reader.enroll(unit)?;
    }
    for (header, selector) in reads {
        let guard = unit.guard(journal.root())?;
        let h = journal.load_with_unit(&guard, unit)?;
        let c = h
            .latest
            .as_ref()
            .ok_or(crate::Error("team_controller_authority_unknown"))?;
        let role = c
            .roles
            .iter()
            .find(|r| r.caller == header.caller)
            .ok_or(crate::Error("team_controller_binding"))?;
        if selector.data()["kind"] == "receipt" {
            let original = &selector.data()["request"];
            require(
                original["caller"] == serde_json::json!(role.caller),
                "team_controller_binding",
            )?;
            let operation = original["operation"]
                .as_str()
                .ok_or(crate::Error("team_controller_binding"))?;
            let op = match operation {
                "reserve" => &role.operations.reserve,
                "admit" => &role.operations.admit,
                "cancel" => &role.operations.cancel,
                _ => return Err(crate::Error("team_controller_binding")),
            };
            let op = op.as_ref().ok_or(crate::Error("team_controller_binding"))?;
            require(
                original["request_id"] == op.request_id
                    && crate::coordination::codec::structured_hash(operation, original)?
                        == op.request_sha256,
                "team_controller_binding",
            )?;
        } else {
            require(
                selector.data()["selector"]["caller"] == serde_json::json!(role.caller)
                    && selector.data()["selector"]["reservation_ref"]
                        == serde_json::json!(role.reservation_ref),
                "team_controller_binding",
            )?;
        }
        drop(guard);
        let budget = EffectBudget::new(unit.deadline(), unit.stop().flag())?;
        #[cfg(test)]
        port.select_native_read(engine, &header, &budget)
            .map_err(|_| crate::Error("team_controller_native_unknown"))?;
        let evidence = engine
            .controller_verify_native(&header, selector, &budget)
            .map_err(|_| crate::Error("team_controller_native_unknown"))?;
        let report = port
            .import(engine, header, &evidence, &budget)
            .map_err(|_| crate::Error("team_controller_native_unknown"))?;
        require(
            report.durability == k::types::Durability::Committed,
            "team_controller_native_unknown",
        )?;
    }
    // T proof projection only; this never promotes a local worker exit to fact.
    Ok(())
}

pub(super) trait CleanupPort {
    fn deadline(&self) -> Option<Instant> {
        None
    }
    fn initial_deadline(&self) -> Option<Instant> {
        None
    }
    /// Every nested read, guard and confirmation uses this SAME absolute unit.
    /// Implementations must enroll their selected readers before executing.
    fn call(&mut self, call: CleanupCall, unit: &ControlUnit) -> Result<()>;
}
pub(super) struct CleanupResult {
    pub unknown: bool,
    pub joined: bool,
    pub ledger: Vec<CleanupCall>,
    pub join_deadline: Instant,
}
/// Report-lane wiring supplies owned, nonblocking stop/reap operations. No lane
/// completion is awaited before the native cancellation prefix starts.
pub(crate) trait OwnedReportLane {
    fn request_stop(&mut self);
    fn poll_joined(&mut self) -> bool;
}
/// Always called after native setup/run, including every setup error. Polls all
/// resources concurrently; no callback may hide an ordinary blocking lock wait.
pub(super) fn join_owned(
    workers: &mut WorkerPool,
    reporting: &mut dyn OwnedReportLane,
    end: Instant,
) -> bool {
    workers.begin_stop();
    reporting.request_stop();
    loop {
        let joined = workers.all_reaped() & reporting.poll_joined();
        if joined || Instant::now() >= end {
            return joined;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}
/// Execution is deliberately separate from publication. No failed call skips the
/// remaining owned cleanup, and all unknown slots keep the complete allowance.
pub(super) fn run(
    gate: &ExecutionGate,
    port: &mut impl CleanupPort,
    workers: &mut WorkerPool,
    deadline: Instant,
) -> CleanupResult {
    run_with_clock(gate, port, workers, None, deadline, &RealClock)
}
pub(super) fn run_with_reporting(
    gate: &ExecutionGate,
    port: &mut impl CleanupPort,
    workers: &mut WorkerPool,
    reporting: &mut dyn OwnedReportLane,
    deadline: Instant,
) -> CleanupResult {
    run_with_clock(gate, port, workers, Some(reporting), deadline, &RealClock)
}
trait ScheduleClock {
    fn now(&self) -> Instant;
    fn wait_until(&self, deadline: Instant);
}
struct RealClock;
impl ScheduleClock for RealClock {
    fn now(&self) -> Instant {
        Instant::now()
    }
    fn wait_until(&self, deadline: Instant) {
        while Instant::now() < deadline {
            std::thread::sleep(
                Duration::from_millis(10).min(deadline.saturating_duration_since(Instant::now())),
            );
        }
    }
}
fn run_with_clock(
    gate: &ExecutionGate,
    port: &mut impl CleanupPort,
    workers: &mut WorkerPool,
    mut reporting: Option<&mut dyn OwnedReportLane>,
    deadline: Instant,
    clock: &impl ScheduleClock,
) -> CleanupResult {
    gate.close();
    workers.begin_stop();
    if let Some(lane) = reporting.as_mut() {
        lane.request_stop();
    }
    let deadline = port.deadline().map_or(deadline, |d| d.min(deadline));
    let mut result = CleanupResult {
        unknown: false,
        joined: false,
        ledger: vec![],
        join_deadline: deadline,
    };
    for call in cleanup_schedule() {
        result.ledger.push(call);
        let mut end = deadline.min(clock.now() + call.allowance());
        if call == CleanupCall::StopAndScope {
            end = port.initial_deadline().map_or(end, |d| d.min(end));
        }
        match call {
            CleanupCall::GlobalEvidenceWait => {
                #[cfg(test)]
                let mut timing =
                    super::measurement::Span::new(super::measurement::Metric::GlobalStopWait, 0);
                // ONE wait starts only after every cancel prefix decision.
                clock.wait_until(end);
                #[cfg(test)]
                timing.finish(super::measurement::Status::Ok);
            }
            CleanupCall::ConcurrentOwnedJoin => {
                // Resource ownership survives native authority expiry. This is
                // the one join allowance, not permission for another native unit.
                end = clock.now() + call.allowance();
                result.join_deadline = end;
                loop {
                    let workers_joined = workers.all_reaped();
                    let lane_joined = reporting.as_mut().is_none_or(|lane| lane.poll_joined());
                    if workers_joined && lane_joined {
                        result.joined = true;
                        break;
                    }
                    if Instant::now() >= end {
                        break;
                    }
                    std::thread::sleep(
                        Duration::from_millis(10)
                            .min(end.saturating_duration_since(Instant::now())),
                    );
                }
                result.unknown |= !result.joined;
            }
            _ => {
                let call_result = ControlUnit::new(end, SharedStop::new()).and_then(|unit| {
                    port.call(call, &unit)?;
                    unit.check()
                });
                #[cfg(test)]
                if let Err(error) = &call_result {
                    eprintln!("T_CLEANUP call={call:?} error={}", error.code());
                }
                result.unknown |= call_result.is_err();
            }
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    #[test]
    fn active_cleanup_boundary_expired_native_units_never_restart_but_resources_join() {
        struct Port {
            end: Instant,
            calls: usize,
        }
        impl CleanupPort for Port {
            fn deadline(&self) -> Option<Instant> {
                Some(self.end)
            }
            fn call(&mut self, _: CleanupCall, unit: &ControlUnit) -> Result<()> {
                assert!(unit.deadline() <= self.end);
                assert!(Instant::now() < self.end);
                self.calls += 1;
                loop {
                    unit.pause()?;
                }
            }
        }
        struct Lane(Option<std::thread::JoinHandle<()>>, SharedStop);
        impl OwnedReportLane for Lane {
            fn request_stop(&mut self) {
                self.1.close();
            }
            fn poll_joined(&mut self) -> bool {
                if self.0.as_ref().is_some_and(|t| t.is_finished()) {
                    self.0.take().unwrap().join().unwrap();
                }
                self.0.is_none()
            }
        }
        impl Drop for Lane {
            fn drop(&mut self) {
                self.1.close();
                if let Some(t) = self.0.take() {
                    t.join().unwrap();
                }
            }
        }
        let started = Instant::now();
        let native_end = started + Duration::from_millis(30);
        let mut port = Port {
            end: native_end,
            calls: 0,
        };
        let stop = SharedStop::new();
        let stopped = stop.clone();
        let mut lane = Lane(
            Some(std::thread::spawn(move || {
                while !stopped.is_closed() {
                    std::thread::sleep(Duration::from_millis(1));
                }
                std::thread::sleep(Duration::from_millis(120));
            })),
            stop,
        );
        let mut workers = WorkerPool::new();
        let result = run_with_reporting(
            &ExecutionGate::new(),
            &mut port,
            &mut workers,
            &mut lane,
            started + cleanup_bound(),
        );
        assert_eq!(
            port.calls, 1,
            "no callbacks/claims/publications may start after native expiry"
        );
        assert!(result.unknown && result.joined);
        assert_eq!(result.ledger, cleanup_schedule());
        assert!(Instant::now() > native_end);
        assert!(started.elapsed() < Duration::from_secs(2));
        assert!(lane.0.is_none());
    }
    struct Clock(Cell<Instant>);
    impl ScheduleClock for Clock {
        fn now(&self) -> Instant {
            self.0.get()
        }
        fn wait_until(&self, deadline: Instant) {
            self.0.set(deadline);
        }
    }
    struct Port<'a> {
        clock: &'a Clock,
        calls: Vec<(CleanupCall, Instant)>,
        gate: &'a ExecutionGate,
    }
    impl CleanupPort for Port<'_> {
        fn call(&mut self, call: CleanupCall, unit: &ControlUnit) -> Result<()> {
            assert!(
                self.gate.lock_open().is_err(),
                "stop gate closes before publication"
            );
            assert_eq!(unit.deadline(), self.clock.now() + call.allowance());
            self.calls.push((call, self.clock.now()));
            self.clock.wait_until(unit.deadline());
            // Even an unpublishable stop cannot prevent local cleanup scheduling.
            if call == CleanupCall::StopAndScope {
                return Err(crate::Error("pending"));
            }
            Ok(())
        }
    }
    #[test]
    fn executable_ledger_runs_all_prefixes_then_one_global_wait_then_suffixes() {
        let start = Instant::now();
        let clock = Clock(Cell::new(start));
        let gate = ExecutionGate::new();
        let mut port = Port {
            clock: &clock,
            calls: vec![],
            gate: &gate,
        };
        let mut workers = WorkerPool::new();
        let result = run_with_clock(
            &gate,
            &mut port,
            &mut workers,
            None,
            start + Duration::from_secs(121),
            &clock,
        );
        assert!(result.unknown && result.joined);
        assert_eq!(result.ledger, cleanup_schedule());
        let last_prefix = port
            .calls
            .iter()
            .find(|(c, _)| *c == CleanupCall::CancelImport(3))
            .unwrap()
            .1;
        let first_suffix = port
            .calls
            .iter()
            .find(|(c, _)| *c == CleanupCall::Inspect(0))
            .unwrap()
            .1;
        assert_eq!(
            first_suffix.duration_since(last_prefix),
            Duration::from_secs(8)
        );
        assert_eq!(port.calls.len(), 38);
    }
}
