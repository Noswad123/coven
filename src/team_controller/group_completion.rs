//! Closed SourceFamily checkpoint issuer. No scheduler or execution capability.
use super::{budget::*, checkpoint_read::*, effect, host::*, journal::*, types::*, *};
pub(crate) use super::{
    group_admission::{CompletionDisposition, FencePin, NormalAdmission},
    run::NativeInput,
};
use crate::{
    coordination::native::group_completion as k,
    storage::{SystemEvidenceIo, WorkspaceGuard},
};
use std::{
    cell::{Cell, RefCell},
    path::Path,
    rc::Rc,
    sync::{
        Arc, OnceLock, Weak,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

pub(crate) struct Units {
    pub(crate) t: Arc<ControlUnit>,
    pub(crate) k: Arc<crate::coordination::native::EffectBudget>,
}
#[derive(Clone, Default, Debug)]
pub(crate) struct PublicationTruth {
    pub(crate) attempted: bool,
    pub(crate) intent_verified: bool,
    pub(crate) intent_outstanding: bool,
    pub(crate) stage_acknowledged: bool,
    pub(crate) confirm_observed: bool,
    pub(crate) finish_verified: bool,
    pub(crate) ordinary: Option<serde_json::Value>,
    pub(crate) returned_result: Option<serde_json::Value>,
    pub(crate) before_inventory: Option<serde_json::Value>,
    pub(crate) latest_inventory: Option<serde_json::Value>,
    pub(crate) pair_bytes: usize,
    pub(crate) log_bytes: usize,
    pub(crate) charges: Option<(usize, usize, usize, usize)>,
    pub(crate) log_poisoned: bool,
    pub(crate) original_stop_closed: bool,
    pub(crate) original_fence_set: bool,
    pub(crate) bound_stop_closed: bool,
    pub(crate) bound_clone_fenced: bool,
}
#[derive(Default)]
pub(super) struct Progress(pub(super) RefCell<PublicationTruth>);
impl Progress {
    pub(super) fn note(&self, event: super::local_checkpoint::Event) {
        use super::local_checkpoint::Event;
        let mut p = self.0.borrow_mut();
        match event {
            Event::OwnershipIntentVerified => {
                p.intent_verified = true;
                p.intent_outstanding = true;
            }
            Event::PublicationAttempted => p.attempted = true,
            Event::StageAcknowledged => p.stage_acknowledged = true,
            Event::ConfirmObserved => p.confirm_observed = true,
            Event::FinishVerified => {
                p.finish_verified = true;
                p.intent_outstanding = false;
            }
            _ => (),
        }
    }
}
impl Units {
    pub(crate) fn foreign_for_fault(original: &Self) -> Result<Arc<Self>> {
        Self::bind(ControlUnit::new(
            original.t.deadline(),
            original.t.stop().clone(),
        )?)
    }
    fn bind(t: ControlUnit) -> Result<Arc<Self>> {
        let t = Arc::new(t);
        let k = crate::coordination::native::linked_history_context::original_budget(&t)?;
        Ok(Arc::new(Self { t, k }))
    }
    pub(crate) fn check(&self) -> Result<()> {
        require(
            Arc::ptr_eq(self.t.controlled_native_budget()?, &self.k),
            "group_original_units",
        )?;
        self.t.check()?;
        self.k.check()
    }
}
pub(crate) struct Parent {
    journal: Rc<Journal>,
    owner: Option<effect::LiveOwner>,
    gate: ExecutionGate,
    plan: Plan,
    allowance: Duration,
    pub(crate) setup: Arc<Units>,
    fence: FencePin,
    inflight: bool,
    scope: Arc<ParentScope>,
    active: RefCell<Option<Arc<Target>>>,
    group: RefCell<Option<Arc<k::GroupKey>>>,
    disposition: CompletionDisposition,
}
struct ParentScope {
    live: AtomicBool,
    last: AtomicU64,
    origin: Arc<CheckpointReadOrigin>,
    fence: FencePin,
    target: OnceLock<Weak<Target>>,
}
pub(crate) struct Target {
    pub(crate) units: Arc<Units>,
    pub(crate) plan: Plan,
    prior: Checkpoint,
    pub(crate) origin: Arc<CheckpointReadOrigin>,
    pub(crate) read_key: Arc<CheckpointReadKey>,
    gate: ExecutionGate,
    pub(crate) fence: FencePin,
    pub(crate) clock: k::ClockPin,
    owner_deadline: Instant,
    wall_deadline: u64,
    charges: (usize, usize, usize, usize),
    accounting_baseline: serde_json::Value,
    inventory: std::path::PathBuf,
    resources: Arc<Vec<super::local_checkpoint::Resource>>,
    scope: Arc<ParentScope>,
    import_group: Option<Arc<k::GroupKey>>,
}
impl Target {
    pub(crate) fn require_import_group(&self, group: &Arc<k::GroupKey>) -> Result<()> {
        require(
            self.import_group
                .as_ref()
                .is_some_and(|selected| Arc::ptr_eq(selected, group))
                && self
                    .scope
                    .target
                    .get()
                    .is_some_and(|selected| std::ptr::eq(selected.as_ptr(), self))
                && !self.closed_gate(),
            "group_original_import_owner",
        )?;
        self.units.check()?;
        let now = self.clock.sample()?;
        require(now >= self.clock_floor(), "group_import_clock_regression")?;
        self.pure_owner(now)
    }
    pub(crate) fn terminal_import_group(&self) -> Result<Arc<k::GroupKey>> {
        let group = self
            .import_group
            .as_ref()
            .ok_or(crate::Error("group_terminal_import_required"))?;
        self.require_import_group(group)?;
        Ok(group.clone())
    }
    pub(crate) fn baseline_publication(&self) -> PublicationTruth {
        PublicationTruth {
            charges: Some(self.charges),
            before_inventory: Some(self.accounting_baseline.clone()),
            latest_inventory: Some(self.accounting_baseline.clone()),
            ..PublicationTruth::default()
        }
    }
    pub(crate) fn scope_check(&self, fence: &FencePin) -> Result<()> {
        require(
            self.scope.live.load(Ordering::Acquire)
                && self.scope.fence.same(fence)
                && self.fence.same(fence)
                && Arc::ptr_eq(&self.origin, &self.scope.origin)
                && self.units.t.stop().installed_normal_fence()?.same(fence)
                && Arc::ptr_eq(&self.units.t.stop().flag(), &self.gate.stop_flag().flag()),
            "group_original_scope",
        )
    }
    pub(crate) fn advance_clock(&self, clock: &k::ClockPin, now: u64) -> Result<()> {
        require(self.clock.same(clock), "group_original_clock_identity")?;
        let last = self.scope.last.load(Ordering::Acquire);
        require(now >= last, "group_scope_clock_regression")?;
        self.scope.last.store(now, Ordering::Release);
        Ok(())
    }
    pub(crate) fn clock_floor(&self) -> u64 {
        self.scope.last.load(Ordering::Acquire)
    }
    pub(crate) fn closed_gate(&self) -> bool {
        self.gate.stop_flag().is_closed()
    }
    pub(crate) fn matches_owner(&self, checkpoint: &serde_json::Value) -> bool {
        checkpoint["owner_ref"] == serde_json::json!(self.prior.owner_ref)
            && checkpoint["handle_ref"] == serde_json::json!(self.prior.handle_ref)
    }
    pub(crate) fn validate_resources(&self, forbidden: &[(u64, u64)]) -> Result<()> {
        for (index, resource) in self.resources.iter().enumerate() {
            resource.check()?;
            require(
                !forbidden.contains(&resource.id)
                    && !self.resources[..index].iter().any(|r| r.id == resource.id),
                "group_t_write_alias",
            )?;
            if let Some(original) = &resource.roster {
                let mut names = std::fs::read_dir(&resource.path)?
                    .take(259)
                    .map(|e| e.map(|e| e.file_name()))
                    .collect::<std::io::Result<Vec<_>>>()?;
                require(names.len() <= 258, "group_t_roster_bound")?;
                if resource
                    .path
                    .file_name()
                    .is_some_and(|n| n == "team-controller-v1")
                {
                    names.retain(|n| n != "000005.json" && n != "000006.json");
                }
                names.sort();
                require(names == *original, "group_t_original_namespace")?;
            }
        }
        Ok(())
    }
    pub(crate) fn tamper_log_for_fault(&self, root: &Path, fault: k::Fault) -> Result<()> {
        let log = self.inventory.join("ownership.log");
        match fault {
            k::Fault::ForkLogInode => {
                let raw = std::fs::read(&log)?;
                std::fs::remove_file(&log)?;
                std::fs::write(&log, raw)?;
            }
            k::Fault::ForkLogPrefix => {
                use std::os::unix::fs::FileExt;
                std::fs::OpenOptions::new()
                    .write(true)
                    .open(&log)?
                    .write_all_at(b"X", 0)?;
            }
            k::Fault::ExtraTFrame => {
                std::fs::write(root.join(DIRECTORY).join("000007.json"), b"{}")?
            }
            _ => return Err(crate::Error("group_unsupported_log_fault")),
        }
        Ok(())
    }
    pub(crate) fn try_open(&self) -> Result<std::sync::MutexGuard<'_, bool>> {
        self.gate.try_lock_open()
    }
    pub(crate) fn hold_gate_for_fault(&self) -> Result<std::sync::MutexGuard<'_, bool>> {
        self.gate.lock_open()
    }
    pub(crate) fn poison_gate_for_fault(&self) {
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _held = self.gate.lock_open().unwrap();
            panic!("controlled group gate poison");
        }));
    }
    pub(crate) fn pure_owner(&self, now: u64) -> Result<()> {
        self.scope_check(&self.fence)?;
        require(
            !self.fence.is_fenced()
                && self.prior.owner_ref.is_some()
                && self.prior.handle_ref.is_some()
                && Instant::now() < self.owner_deadline
                && now < self.wall_deadline,
            "group_owner_pins",
        )
    }
}
impl Parent {
    pub(crate) fn prepare(
        root: &Path,
        inventory: &Path,
        plan: Plan,
    ) -> Result<(Self, NormalAdmission)> {
        Self::prepare_with_disposition(root, inventory, plan, CompletionDisposition::FollowVerify)
    }
    pub(crate) fn prepare_terminal(
        root: &Path,
        inventory: &Path,
        plan: Plan,
    ) -> Result<(Self, NormalAdmission)> {
        Self::prepare_with_disposition(root, inventory, plan, CompletionDisposition::Terminal)
    }
    fn prepare_with_disposition(
        root: &Path,
        inventory: &Path,
        plan: Plan,
        disposition: CompletionDisposition,
    ) -> Result<(Self, NormalAdmission)> {
        let admission = match disposition {
            CompletionDisposition::FollowVerify => NormalAdmission::new(),
            CompletionDisposition::Terminal => NormalAdmission::terminal(),
        };
        let fence = admission.fence_pin();
        let gate = ExecutionGate::new();
        gate.stop_flag().install_normal_fence(fence.clone())?;
        let config = match std::env::var("COVEN_CONTROLLED_METADATA_TIMEOUT_MS") {
            Ok(value) => Some(value),
            Err(std::env::VarError::NotPresent) => None,
            Err(_) => return Err(crate::Error("group_controlled_timeout")),
        };
        let allowance = super::local_checkpoint::timeout(config.as_deref())?;
        let setup = Units::bind(ControlUnit::new(
            Instant::now() + allowance,
            gate.stop_flag().clone(),
        )?)?;
        let journal = Rc::new(Journal::new(TrustedControllerCaller::controlled(
            root,
            inventory,
            vec![plan.clone()],
            true,
        )?));
        let scope = Arc::new(ParentScope {
            live: AtomicBool::new(true),
            last: AtomicU64::new(10),
            origin: journal.checkpoint_read_origin(),
            fence: fence.clone(),
            target: OnceLock::new(),
        });
        Ok((
            Self {
                journal,
                owner: None,
                gate,
                plan,
                allowance,
                setup,
                fence,
                inflight: false,
                scope,
                active: RefCell::new(None),
                group: RefCell::new(None),
                disposition,
            },
            admission,
        ))
    }
    pub(crate) fn authorize_admission(&self, admission: &NormalAdmission) -> Result<()> {
        let valid = admission.disposition() == self.disposition
            && admission.matches_fence(&self.fence)
            && self.scope.fence.same(&self.fence)
            && Arc::ptr_eq(&self.scope.origin, &self.journal.checkpoint_read_origin())
            && self
                .gate
                .stop_flag()
                .installed_normal_fence()?
                .same(&self.fence)
            && Arc::ptr_eq(&self.setup.t.stop().flag(), &self.gate.stop_flag().flag())
            && !self.fence.is_fenced()
            && self.scope.live.load(Ordering::Acquire);
        if !valid {
            self.fence.fence();
            admission.fence_pin().fence();
        }
        require(valid, "group_original_admission")?;
        drop(self.gate.try_lock_open()?);
        Ok(())
    }
    fn target_binding(&self, target: &Arc<Target>, journal: &Journal) -> Result<()> {
        require(
            Arc::ptr_eq(&journal.checkpoint_read_origin(), &target.origin)
                && Arc::ptr_eq(&self.scope, &target.scope)
                && self.gate.same(&target.gate)
                && self.fence.same(&target.fence)
                && self
                    .active
                    .borrow()
                    .as_ref()
                    .is_some_and(|t| Arc::ptr_eq(t, target)),
            "group_parent_journal_scope",
        )?;
        target.scope_check(&self.fence)
    }
    pub(crate) fn start(
        &mut self,
        clock: k::ClockPin,
    ) -> Result<(Arc<Target>, CheckpointReadSelection)> {
        require(!self.inflight && self.owner.is_none(), "group_parent_busy")?;
        self.inflight = true;
        let now = clock.sample()?;
        let (record, mut secret) = starting(
            &self.plan,
            Request {
                contract: CONTRACT.into(),
                authority_id: self.plan.authority_id.clone(),
                request_id: "group-run".into(),
                expected_revision: 0,
                at_unix_ms: now,
                operation: Operation::Run,
                payload: RequestPayload::Run(PlanSelector {
                    plan_ref: reference(Domain::Plan, &self.plan)?,
                }),
            },
        )?;
        let owner_record = owner_record(
            &record,
            &reference(Domain::Owner, &"controlled-group-owner")?,
            "0".repeat(64),
            now,
        )?;
        let started = self.journal.start(
            record,
            secret,
            &owner_record,
            &self.setup.t,
            &SystemEvidenceIo,
        );
        secret.fill(0);
        let (start, permit) = started?;
        require(
            start.durability == Durability::Committed,
            "group_start_committed",
        )?;
        let owner_result = self
            .journal
            .apply(owner_record, &self.setup.t, &SystemEvidenceIo)?;
        require(
            owner_result.durability == Durability::Committed,
            "group_owner_committed",
        )?;
        let owner = effect::LiveOwner::from_start(
            permit.ok_or(crate::Error("group_start_permit"))?,
            &self.journal,
            self.gate.clone(),
            &self.setup.t,
        )?;
        let units = Units::bind(owner.unit_at(Instant::now() + self.allowance, now)?)?;
        let guard = units.t.guard(self.journal.root())?;
        let h = self.journal.load_with_unit(&guard, &units.t)?;
        let charges = h.group_charges();
        let accounting_baseline = h.group_inventory_data()?;
        let prior = h.latest.ok_or(crate::Error("group_prior"))?;
        let mut selection = self.journal.fork_checkpoint_read(&guard, &units.t)?;
        if self.disposition == CompletionDisposition::Terminal {
            selection.terminal_shared_ancestor();
        }
        use super::local_checkpoint::Resource;
        let mut resources = vec![
            Resource::capture(self.journal.root().join(DIRECTORY), true, false)?,
            Resource::capture(self.journal.inventory_root().to_owned(), true, false)?,
            Resource::capture(self.journal.inventory_root().join("catalog"), false, true)?,
            Resource::capture(
                self.journal.inventory_root().join("ownership.log"),
                false,
                false,
            )?,
            Resource::capture(
                self.journal.root().join(DIRECTORY).join(".batch.lock"),
                false,
                true,
            )?,
        ];
        for revision in 1..=4 {
            resources.push(Resource::capture(
                self.journal
                    .root()
                    .join(DIRECTORY)
                    .join(format!("{revision:06}.json")),
                false,
                true,
            )?);
        }
        let wall_deadline = prior.deadline_unix_ms;
        let target = Arc::new(Target {
            units,
            plan: self.plan.clone(),
            prior,
            origin: self.journal.checkpoint_read_origin(),
            read_key: selection.key(),
            gate: self.gate.clone(),
            fence: self.fence.clone(),
            clock,
            owner_deadline: owner.deadline(),
            wall_deadline,
            charges,
            accounting_baseline,
            inventory: self.journal.inventory_root().to_owned(),
            resources: Arc::new(resources),
            scope: self.scope.clone(),
            // This selection exists only after the genuine Start/Owner and fork.
            // LiveOwner's Drop closes the same original gate checked by Target.
            import_group: (self.disposition == CompletionDisposition::Terminal)
                .then(k::GroupKey::terminal_import),
        });
        drop(guard);
        self.owner = Some(owner);
        self.scope
            .target
            .set(Arc::downgrade(&target))
            .map_err(|_| crate::Error("group_original_target_already_selected"))?;
        *self.active.borrow_mut() = Some(target.clone());
        Ok((target, selection))
    }
    pub(crate) fn publish(&self, capsule: k::Capsule, fault: k::Fault) -> ParentReply {
        let target = capsule.target().clone();
        let ordinary = RefCell::new(None);
        let close = RefCell::new(None);
        let progress = Rc::new(Progress(RefCell::new(target.baseline_publication())));
        let final_error = Cell::new(None);
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| -> Result<()> {
            let foreign;
            let journal = if fault == k::Fault::ForeignJournal {
                foreign = self.journal.distinct_checkpoint_reader_for_fault()?;
                capsule.note_fault();
                &foreign
            } else {
                self.journal.as_ref()
            };
            self.target_binding(&target, journal)?;
            if self.disposition == CompletionDisposition::Terminal {
                target.require_import_group(&capsule.group())?;
            }
            capsule.pre_publish()?;
            *self.group.borrow_mut() = Some(capsule.group());
            let next = effect::map_native_facts(
                journal,
                &target.prior,
                capsule.proof(),
                target.clock.sample()?,
                &target.units.t,
            )?;
            let record = effect::checkpoint_record(
                &target.prior,
                next,
                "group-composer-import".into(),
                target.clock.sample()?,
                None,
                None,
            )?;
            let window = Window {
                journal,
                capsule: &capsule,
                record: &record,
                ordinary: &ordinary,
                close: &close,
                fault,
                progress: progress.clone(),
            };
            let io = GroupIo {
                fault,
                capsule: &capsule,
            };
            journal.qualified_group(&record, &target.units.t, &io, &window)
        }));
        let ordinary = ordinary.into_inner();
        let close = close.into_inner();
        let returned = capsule.retire_parent();
        let completion = if matches!(result, Ok(Ok(()))) {
            close.and_then(|expected| {
                if let Err(e) = returned.final_parent_cut() {
                    final_error.set(Some(e.code()));
                    return None;
                }
                Some(GroupCompletion {
                    group: returned.group(),
                    target: target.clone(),
                    expected,
                })
            })
        } else {
            None
        };
        if completion.is_none() {
            self.fence.fence();
        }
        let mut publication = progress.0.borrow().clone();
        publication.original_stop_closed = self.gate.stop_flag().is_closed();
        publication.original_fence_set = self.fence.is_fenced();
        let bound = target.units.t.stop().clone();
        publication.bound_stop_closed = bound.is_closed();
        publication.bound_clone_fenced = bound
            .installed_normal_fence()
            .is_ok_and(|pin| pin.is_fenced());
        let error = match result {
            Ok(Err(e)) => Some(e.code()),
            Err(_) => Some("group_parent_panicked"),
            _ => final_error.get(),
        };
        if completion.is_some() {
            returned.note_completion_issued();
        }
        ParentReply {
            returned,
            completion,
            ordinary,
            publication,
            error,
        }
    }
    pub(crate) fn fence(&self) {
        self.fence.fence();
    }
    pub(crate) fn next_units(&self, target: &Target) -> Result<Arc<Units>> {
        require(
            self.disposition == CompletionDisposition::FollowVerify,
            "group_terminal_no_continuation",
        )?;
        require(!self.inflight, "group_parent_reply_unhandled")?;
        require(
            self.active
                .borrow()
                .as_ref()
                .is_some_and(|t| std::ptr::eq(t.as_ref(), target)),
            "group_next_original_target",
        )?;
        let now = target.clock.sample()?;
        target.advance_clock(&target.clock, now)?;
        target.pure_owner(now)?;
        Units::bind(
            self.owner
                .as_ref()
                .ok_or(crate::Error("group_owner_missing"))?
                .unit_at(Instant::now() + self.allowance, now)?,
        )
    }
    pub(crate) fn authorize_continuation_transport(&self, target: &Arc<Target>) -> Result<()> {
        require(
            self.disposition == CompletionDisposition::FollowVerify,
            "group_terminal_no_continuation",
        )?;
        require(!self.inflight, "group_parent_reply_unhandled")?;
        self.target_binding(target, &self.journal)?;
        require(
            self.group.borrow().is_some() && !self.fence.is_fenced(),
            "group_continuation_transport",
        )
    }
    pub(crate) fn handle_accept(
        &mut self,
        permit: k::ContinuationPermit,
    ) -> Result<k::ContinuationPermit> {
        require(
            self.disposition == CompletionDisposition::FollowVerify,
            "group_terminal_no_continuation",
        )?;
        require(
            self.inflight && !self.fence.is_fenced(),
            "group_parent_accept",
        )?;
        let target = self.active.borrow();
        let target = target.as_ref().ok_or(crate::Error("group_accept_target"))?;
        self.target_binding(target, &self.journal)?;
        permit.check_parent(
            target,
            self.group
                .borrow()
                .as_ref()
                .ok_or(crate::Error("group_accept_group"))?,
            &self.fence,
        )?;
        target.units.check()?; // Reply handling still belongs to G1, never G2.
        target.advance_clock(&target.clock, permit.clock_floor())?;
        let now = target.clock.sample()?;
        target.advance_clock(&target.clock, now)?;
        target.pure_owner(now)?;
        self.inflight = false;
        Ok(permit)
    }
    pub(crate) fn stop_clone(&self) {
        self.gate.stop_flag().clone().close();
    }
    pub(crate) fn handle_terminal_accept(&mut self, accepted: k::TerminalAcceptance) -> Result<()> {
        require(
            self.disposition == CompletionDisposition::Terminal && self.inflight,
            "group_terminal_parent_accept",
        )?;
        let target = self.active.borrow();
        let target = target
            .as_ref()
            .ok_or(crate::Error("group_terminal_accept_target"))?;
        self.target_binding(target, &self.journal)?;
        let floor = accepted.check_parent(target)?;
        target.units.check()?;
        target.advance_clock(&target.clock, floor)?;
        target.pure_owner(target.clock.sample()?)?;
        self.inflight = false;
        Ok(())
    }
    pub(crate) fn raw_stop(&self) {
        self.gate
            .stop_flag()
            .flag()
            .store(true, std::sync::atomic::Ordering::Release);
    }
    pub(crate) fn drop_owner(&mut self) {
        self.owner.take();
    }
    pub(crate) fn foreign_fork_for_fault(
        &self,
        target: &Target,
    ) -> Result<CheckpointReadSelection> {
        let journal = self.journal.distinct_checkpoint_reader_for_fault()?;
        let guard = target.units.t.guard(self.journal.root())?;
        journal.fork_checkpoint_read(&guard, &target.units.t)
    }
    pub(crate) fn foreign_target_for_fault(&self, target: &Target) -> Result<Arc<Target>> {
        let journal = self.journal.distinct_checkpoint_reader_for_fault()?;
        let origin = journal.checkpoint_read_origin();
        Ok(Arc::new(Target {
            units: target.units.clone(),
            plan: target.plan.clone(),
            prior: target.prior.clone(),
            origin: origin.clone(),
            read_key: target.read_key.clone(),
            gate: target.gate.clone(),
            fence: target.fence.clone(),
            clock: target.clock.clone(),
            owner_deadline: target.owner_deadline,
            wall_deadline: target.wall_deadline,
            charges: target.charges,
            accounting_baseline: target.accounting_baseline.clone(),
            inventory: target.inventory.clone(),
            resources: target.resources.clone(),
            import_group: target.import_group.clone(),
            scope: Arc::new(ParentScope {
                live: AtomicBool::new(true),
                last: AtomicU64::new(target.clock_floor()),
                origin,
                fence: target.fence.clone(),
                target: OnceLock::new(),
            }),
        }))
    }
}
impl Drop for Parent {
    fn drop(&mut self) {
        self.scope.live.store(false, Ordering::Release);
        self.fence.fence();
    }
}
pub(crate) struct ParentReply {
    pub(crate) returned: k::ReturnedRead,
    pub(crate) completion: Option<GroupCompletion>,
    ordinary: Option<MutationResult>,
    pub(crate) publication: PublicationTruth,
    pub(crate) error: Option<&'static str>,
}
impl ParentReply {
    pub(crate) fn committed(&self) -> bool {
        self.ordinary.is_some()
    }
}
pub(crate) struct GroupCompletion {
    group: Arc<k::GroupKey>,
    target: Arc<Target>,
    expected: ExpectedCheckpoint,
}
impl GroupCompletion {
    pub(crate) fn check(&self, group: &Arc<k::GroupKey>, target: &Arc<Target>) -> Result<()> {
        require(
            Arc::ptr_eq(group, &self.group) && Arc::ptr_eq(target, &self.target),
            "group_completion_identity",
        )
    }
    pub(crate) fn expected(&self) -> &ExpectedCheckpoint {
        &self.expected
    }
}
struct GroupIo<'a> {
    fault: k::Fault,
    capsule: &'a k::Capsule,
}
impl crate::storage::EvidenceIo for GroupIo<'_> {}
impl super::publication::OwnershipLogIo for GroupIo<'_> {
    fn ownership_intent_verified(&self) -> Result<()> {
        if matches!(
            self.fault,
            k::Fault::SealedBeginError | k::Fault::SealedBeginPanic
        ) {
            self.capsule.note_fault();
            if self.fault == k::Fault::SealedBeginPanic {
                panic!("controlled panic after verified sealed BEGIN");
            }
            return Err(crate::Error("group_sealed_begin_io_error"));
        }
        Ok(())
    }
    fn sync_ownership_log(&self, file: &std::fs::File) -> std::io::Result<()> {
        SystemEvidenceIo.sync_ownership_log(file)?;
        if self.fault == k::Fault::JournalUncertain {
            self.capsule.note_fault();
            return Err(std::io::Error::other(
                "controlled group ownership uncertainty",
            ));
        }
        Ok(())
    }
}
pub(super) struct Window<'a> {
    journal: &'a Journal,
    capsule: &'a k::Capsule,
    record: &'a Record,
    ordinary: &'a RefCell<Option<MutationResult>>,
    close: &'a RefCell<Option<ExpectedCheckpoint>>,
    fault: k::Fault,
    pub(super) progress: Rc<Progress>,
}
impl Window<'_> {
    pub(super) fn intent_outstanding(&self) -> bool {
        self.progress.0.borrow().intent_outstanding
    }
    pub(super) fn ordinary_committed(&self) -> bool {
        self.ordinary.borrow().is_some()
    }
    pub(super) fn partial_publication(&self) -> bool {
        let p = self.progress.0.borrow();
        p.stage_acknowledged || p.confirm_observed
    }
    pub(super) fn journal_uncertainty(&self, poisoned: bool) {
        self.progress.0.borrow_mut().log_poisoned = poisoned;
    }
    pub(super) fn entry(&self, h: &History, unit: &ControlUnit) -> Result<()> {
        let t = self.capsule.target();
        self.progress.0.borrow_mut().charges = Some(h.group_charges());
        self.progress.0.borrow_mut().before_inventory = Some(h.group_inventory_data()?);
        require(
            h.frames == 4
                && h.entries.len() == 2
                && !h.entries.contains_key(&self.record.request.request_id)
                && h.pending.is_none()
                && h.group_storage_clean()
                && h.latest.as_ref() == Some(&t.prior)
                && std::ptr::eq(unit, t.units.t.as_ref())
                && h.group_charges() == t.charges
                && self.record.request.expected_revision == 4
                && self.record.checkpoint.revision == 5
                && self.record.checkpoint.phase == Phase::ComposerReserved
                && self.record.checkpoint.next_gate == "contributors"
                && self.record.claim.is_none()
                && self.record.owner.is_none()
                && self.record.handle.is_none(),
            "group_checkpoint_entry",
        )?;
        self.capsule
            .check_checkpoint(&serde_json::to_value(&self.record.checkpoint)?)?;
        super::journal::preserve(&t.prior, &self.record.checkpoint)
    }
    pub(super) fn check(
        &self,
        boundary: super::local_checkpoint::Boundary,
        guard: &WorkspaceGuard,
        h: &History,
    ) -> Result<()> {
        self.progress.0.borrow_mut().latest_inventory = Some(h.group_inventory_data()?);
        self.capsule.parent_fault(boundary, self.fault)?;
        self.capsule.validate(guard)
    }
    pub(super) fn after_ordinary(
        &self,
        ordinary: &Result<MutationResult>,
        guard: &WorkspaceGuard,
        unit: &ControlUnit,
    ) -> Result<()> {
        if let Ok(result) = ordinary {
            self.progress.0.borrow_mut().returned_result = Some(serde_json::to_value(result)?);
            if result.durability == Durability::Committed {
                *self.ordinary.borrow_mut() = Some(result.clone());
                self.progress.0.borrow_mut().ordinary = Some(serde_json::to_value(result)?);
                let h = self.journal.load_with_unit(guard, unit)?;
                h.complete_for_settlement()?;
                let entry = h
                    .entries
                    .get(&self.record.request.request_id)
                    .ok_or(crate::Error("group_committed_entry"))?;
                let confirm = confirmation(&entry.stage)?;
                self.progress.0.borrow_mut().pair_bytes =
                    encode(&entry.stage)?.len() + encode(&confirm)?.len();
                self.progress.0.borrow_mut().log_bytes =
                    std::fs::metadata(self.journal.inventory_root().join("ownership.log"))?.len()
                        as usize;
                let t = self.capsule.target();
                require(
                    h.frames == 6
                        && h.entries.len() == 3
                        && entry.confirmed
                        && entry.stage.record.as_ref() == Some(self.record)
                        && h.latest.as_ref() == Some(&self.record.checkpoint)
                        && h.group_storage_clean()
                        && h.group_charges() == t.charges,
                    "group_committed_tail",
                )?;
                self.check(super::local_checkpoint::Boundary::AfterOrdinary, guard, &h)?;
                *self.close.borrow_mut() = Some(ExpectedCheckpoint {
                    stage_ref: reference(Domain::Frame, &entry.stage)?,
                    confirm_ref: reference(Domain::Frame, &confirm)?,
                    checkpoint_ref: reference(Domain::Checkpoint, &self.record.checkpoint)?,
                    request_ref: entry.stage.request_ref.clone(),
                });
            }
        }
        Ok(())
    }
}
pub(crate) enum ImportFamily {
    Successful,
    NormalRegression,
}
pub(crate) fn import_members(
    plan: &Plan,
    input: &NativeInput,
    prepared: &ExactRef,
    target: &Target,
    engine: &mut crate::coordination::native::NativeCoordination,
    port: &mut dyn effect::CoordinationPort,
    family: ImportFamily,
    host: Option<&crate::coordination::native::host_import::HostImportAccess>,
) -> Result<bool> {
    let binding = super::run::SelectedNativeImportBinding::successful_composer_reserve(
        plan, 2, input, target, engine, prepared, host,
    )?;
    let clock = Clock::Controlled(target.clock.scalar());
    if matches!(family, ImportFamily::NormalRegression) {
        return super::run::import_normal_reserve_members_only(&binding, engine, port, &clock);
    }
    super::run::import_successful_composer_reserve(&binding, engine, port, &clock).map(|()| false)
}
