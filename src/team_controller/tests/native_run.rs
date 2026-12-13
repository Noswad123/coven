//! Compiled inside the existing K Flow fixture's module, not a wire authority loader.
use super::*;
use crate::coordination::native::EffectBudget;
use crate::team_controller as t;
use std::{io::Write, os::unix::fs::OpenOptionsExt, sync::mpsc, time::Instant};
#[path = "native_approvals.rs"]
mod approvals;
#[path = "dispatcher_cases.rs"]
mod dispatcher_cases;
#[path = "load_case.rs"]
mod load_case;
#[path = "operator_trials.rs"]
mod operator_trials;

#[test]
fn load_entry() {
    use crate::team_controller::measurement as m;
    let Some(_session) = m::session() else {
        return;
    };
    assert_eq!(
        std::env::var("COVEN_T_QUALIFICATION_PROFILE").unwrap(),
        "append-live-directory-enrolled"
    );
    if m::kind() == Some(m::Kind::Metadata) {
        load_case::metadata_stream();
        return;
    }
    let result = normal_case(
        true,
        if m::kind() == Some(m::Kind::IpcStop) {
            5
        } else {
            0
        },
    );
    let status = if result["measurement_censored"] == true {
        m::Status::Censored
    } else if m::kind() == Some(m::Kind::IpcStop) {
        m::classify_stop(&result)
    } else if !result["measurement_parent_error"].is_null() || result["local_reaped"] != true {
        m::Status::Error
    } else if !result["error"].is_null() {
        m::Status::Error
    } else {
        m::Status::Ok
    };
    m::event(m::Metric::SampleOutcome, status);
    if m::kind() == Some(m::Kind::IpcStop) {
        m::stop_evidence(&result);
    }
    m::event(m::Metric::NativeTermination, m::Status::Unknown);
    // Only fixed outcome fields leave the fixture; never print result payloads.
}

fn qualified_directory(
    engine: &NativeCoordination,
) -> Option<crate::coordination::native::EnrolledJournalDirectory> {
    let mut timing = t::measurement::Span::new(t::measurement::Metric::Provision, 1);
    let result = crate::coordination::native::controlled_directory_profile(engine);
    timing.finish(t::measurement::Status::Ok);
    result
}

fn witness(root: &Path, name: &str) -> crate::Result<()> {
    let path = root.join("normal-boundaries.json");
    let mut rows = if path.exists() {
        read_owned(&path)?
    } else {
        json!([])
    };
    let rows = rows
        .as_array_mut()
        .ok_or(crate::Error("controlled_witness"))?;
    rows.push(json!({"step":rows.len() + 1,"name":name}));
    write_owned(&path, &json!(rows));
    Ok(())
}

struct ReadProfiles {
    active: [Cell<usize>; 4],
    profiles: [std::cell::OnceCell<(NativeProfile, Option<ExactRef>)>; 48],
}
impl ReadProfiles {
    fn new() -> Self {
        Self {
            active: std::array::from_fn(|_| Cell::new(0)),
            profiles: std::array::from_fn(|_| std::cell::OnceCell::new()),
        }
    }
}
struct ReadHost {
    base: Box<dyn CoordinationHost>,
    reads: Rc<ReadProfiles>,
}
impl CoordinationHost for ReadHost {
    fn settlement_read_authority(&self) -> crate::Result<Rc<Cell<bool>>> {
        self.base.settlement_read_authority()
    }
    fn controller_retire_semantic_selection(&self) {
        self.base.controller_retire_semantic_selection();
    }
    fn controller_semantic_selection_snapshot(
        &self,
        b: crate::coordination::native::SemanticSelectionBinding<'_>,
    ) -> crate::Result<crate::coordination::native::ControllerSelectionSnapshot> {
        self.base.controller_semantic_selection_snapshot(b)
    }
    fn controller_linked_selection_snapshot(
        &self,
        binding: crate::coordination::native::LinkedSelectionBinding<'_>,
    ) -> crate::Result<crate::coordination::native::ControllerSelectionSnapshot> {
        self.base.controller_linked_selection_snapshot(binding)
    }
    fn controller_selection_snapshot(
        &self,
        b: crate::coordination::native::SelectionBinding<'_>,
    ) -> crate::Result<crate::coordination::native::ControllerSelectionSnapshot> {
        self.base.controller_selection_snapshot(b)
    }
    fn receipt_response_bound(
        &self,
        p: &NativeProfile,
        r: &Value,
    ) -> crate::Result<ReceiptResponseBound> {
        self.base.receipt_response_bound(p, r)
    }
    fn authorize_control(&self, r: &Request, c: &Control) -> crate::Result<()> {
        self.base.authorize_control(r, c)
    }
    fn authorize_read(&self, a: &str) -> crate::Result<()> {
        self.base.authorize_read(a)
    }
    fn profile(&self, r: &ExactRef) -> crate::Result<&NativeProfile> {
        self.base.profile(r)
    }
    fn selected_profile(&self, c: &Control, r: &ExactRef) -> crate::Result<&NativeProfile> {
        match c {
            Control::ImportNative(metadata) => self.import_profile(metadata),
            _ => self.base.selected_profile(c, r),
        }
    }
    fn admission_consent(&self, c: &Caller, r: u64) -> crate::Result<&dyn AdmissionConsent> {
        self.base.admission_consent(c, r)
    }
    fn sources(&self, c: &Caller, r: u64, n: u64) -> crate::Result<SelectedSources<'_>> {
        self.base.sources(c, r, n)
    }
    fn result_store(&self, h: &ImportHeader) -> crate::Result<&RefCell<ArtifactStore>> {
        self.base.result_store(h)
    }
    fn import_profile(&self, m: &ImportMetadata) -> crate::Result<&NativeProfile> {
        let index = ["a", "b", "c", "d"]
            .iter()
            .position(|name| m.header.caller.assignment_id == *name)
            .ok_or(crate::Error("controlled_read_caller"))?;
        let (profile, manifest) = self.reads.profiles[self.reads.active[index].get()]
            .get()
            .ok_or(crate::Error("controlled_read_unselected"))?;
        require(
            profile.profile_ref() == &json!(m.header.profile_ref)
                && manifest == &m.header.source_manifest_ref,
            "controlled_read_scope",
        )?;
        Ok(profile)
    }
}
struct Publisher {
    disk: DiskInventory,
    reads: Rc<ReadProfiles>,
    readers: Vec<Arc<t::ReaderDeadline>>,
    builds: BTreeMap<String, ExactRef>,
    fault: u64,
    semantic_origin: Instant,
    semantic_trace: Vec<Value>,
    semantic_entries: Vec<String>,
    semantic_owner: Option<Rc<crate::coordination::native::ControllerSelectionRevocation>>,
}
fn positive_semantic_floor_remaining(elapsed: Duration) -> Duration {
    Duration::from_millis(1800).saturating_sub(elapsed)
}
#[test]
fn positive_semantic_floor_is_total_duration_not_additive_wait() {
    for (elapsed_ms, remaining_ms) in [(0, 1800), (100, 1700), (1800, 0), (2400, 0)] {
        let elapsed = Duration::from_millis(elapsed_ms);
        let remaining = positive_semantic_floor_remaining(elapsed);
        assert_eq!(remaining, Duration::from_millis(remaining_ms));
        assert_eq!(
            elapsed + remaining,
            elapsed.max(Duration::from_millis(1800))
        );
    }
}
impl t::CoordinationPort for Publisher {
    fn service_current(
        &mut self,
        engine: &mut NativeCoordination,
        request: &Request,
        grant: SemanticAuthorization<'_>,
        clock: &dyn crate::coordination::native::SemanticClock,
        budget: &EffectBudget,
    ) -> NativeResult<MutationReport> {
        let entered = Instant::now();
        self.semantic_entries.push(request.request_id.clone());
        let started_ms = entered
            .saturating_duration_since(self.semantic_origin)
            .as_millis();
        let context = engine.controller_semantic_context(request, grant, clock, budget)?;
        let deadline = budget.absolute_deadline();
        if self.fault == 115 && self.semantic_trace.is_empty() {
            let interloper = req(
                "operator-explicit-interloper",
                request.expected_revision,
                request.at_unix_ms,
                Control::MarkUnknown(MarkUnknown {
                    caller: who("c"),
                    assignment_revision: 1,
                    reason: UnknownReason::NativeUnknown,
                }),
            );
            let report = ControllerJournal(&self.disk).mutate(engine, budget, |engine, io| {
                engine.controller_apply_with(&encode(&interloper).unwrap(), budget, io)
            })?;
            if report.durability != Durability::Committed
                || report.receipt.outcome != Outcome::Recorded
            {
                return Err(Error::new(Reason::StorageUncertain));
            }
        }
        let witness_cut = Rc::new(Cell::new(false));
        let _witness_action = if matches!(self.fault, 117 | 118) && self.semantic_trace.is_empty() {
            let cut = witness_cut.clone();
            let owner = self.semantic_owner.clone().unwrap();
            let fault = self.fault;
            let before = self.disk.evidence().unwrap();
            let frames = before["frames"].as_array().unwrap().len();
            Some(self.disk.backend.action_at_save(11, move |snapshot| {
                assert_eq!(snapshot["frames"].as_array().unwrap().len(), frames + 2);
                assert_ne!(
                    snapshot["budget"], before["budget"],
                    "final budget, not confirm cleanup"
                );
                assert!(snapshot["temps"].as_array().unwrap().is_empty());
                assert!(snapshot["unpublished_holds"].as_array().unwrap().is_empty());
                cut.set(true);
                if fault == 117 {
                    std::thread::sleep(
                        deadline.saturating_duration_since(Instant::now())
                            + Duration::from_millis(25),
                    );
                } else {
                    owner.invalidate();
                }
            }))
        } else {
            None
        };
        let result = ControllerJournal(&self.disk).mutate(engine, budget, |engine, io| {
            if self.fault == 114 && self.semantic_trace.is_empty() {
                let fault = Fault {
                    stage: 2,
                    cleanup_fail: false,
                    create_count: Cell::new(0),
                };
                let owned = OwnedIo {
                    disk: &self.disk,
                    inner: &fault,
                    active: RefCell::new(None),
                };
                engine.controller_service_current_with(request, grant, &context, budget, &owned)
            } else {
                engine.controller_service_current_with(request, grant, &context, budget, io)
            }
        });
        let actual_service_ms = entered.elapsed().as_millis();
        if matches!(self.fault, 116 | 119) && result.is_ok() && self.semantic_trace.is_empty() {
            fs::write(
                self.disk.root.join("operator-plan-recheck"),
                b"first actual service committed",
            )
            .unwrap();
        }
        let mut positive_floor_wait_ms = 0;
        let mut floor_reached = false;
        // Fill only the remainder of a TOTAL duration floor after real service
        // and witness success. Never renew or truncate the original unit to pass.
        let floor_check = if matches!(self.fault, 16 | 100)
            && matches!(request.control, Control::Consume(_))
            && result.is_ok()
        {
            let waiting = Instant::now();
            let checked = (|| -> crate::Result<()> {
                loop {
                    context.postcheck(budget)?;
                    let remaining = positive_semantic_floor_remaining(entered.elapsed());
                    if remaining.is_zero() {
                        return Ok(());
                    }
                    std::thread::sleep(remaining.min(Duration::from_millis(10)));
                }
            })();
            positive_floor_wait_ms = waiting.elapsed().as_millis();
            floor_reached = checked.is_ok();
            checked
        } else {
            Ok(())
        };
        if result.is_ok()
            && ((self.fault == 101 && self.semantic_trace.is_empty())
                || (self.fault == 102 && self.semantic_trace.len() == 1))
        {
            std::thread::sleep(Duration::from_millis(3100));
        }
        if self.fault == 111 && result.is_ok() && self.semantic_trace.is_empty() {
            budget.stop_for_controlled_test();
        }
        if self.fault == 112 && result.is_ok() && self.semantic_trace.is_empty() {
            fs::write(
                self.disk.root.join("operator-first-committed"),
                b"actual first semantic service and witness committed",
            )
            .unwrap();
            while budget.check().is_ok() {
                std::thread::sleep(Duration::from_millis(1));
            }
        }
        if self.fault == 113 && result.is_ok() && self.semantic_trace.is_empty() {
            std::thread::sleep(
                deadline.saturating_duration_since(Instant::now()) + Duration::from_millis(25),
            );
        }
        let post = context.postcheck(budget).and(floor_check);
        self.semantic_trace.push(json!({"key":request.request_id,"at":request.at_unix_ms,"cas":request.expected_revision,"started_ms":started_ms,
            "deadline_ms":deadline.saturating_duration_since(self.semantic_origin).as_millis(),"finished_ms":self.semantic_origin.elapsed().as_millis(),"post_ok":post.is_ok(),"witness_budget_cut":witness_cut.get(),
            "actual_service_ms":actual_service_ms,"positive_floor_wait_ms":positive_floor_wait_ms,"floor_reached":floor_reached && post.is_ok()}));
        let result = result?;
        post.map_err(|_| Error::new(Reason::ReviewBlocked))?;
        Ok(result)
    }
    fn select_native_read(
        &mut self,
        engine: &NativeCoordination,
        header: &ImportHeader,
        budget: &EffectBudget,
    ) -> NativeResult<()> {
        let select = || -> crate::Result<()> {
            budget.check()?;
            require(
                self.readers.len() == 4
                    && self.readers.iter().enumerate().all(|(i, cell)| {
                        self.readers[..i]
                            .iter()
                            .all(|prior| !Arc::ptr_eq(prior, cell))
                    }),
                "controlled_read_binding",
            )?;
            let index = ["a", "b", "c", "d"]
                .iter()
                .position(|name| header.caller.assignment_id == *name)
                .ok_or(crate::Error("controlled_read_caller"))?;
            require(
                (1..=3).contains(&header.assignment_revision),
                "controlled_read_revision",
            )?;
            let name = ["a", "b", "c", "d"][index];
            let reader = self
                .readers
                .get(index)
                .cloned()
                .ok_or(crate::Error("controlled_read_binding"))?;
            reader.controlled_check_budget(budget)?;
            let build = self
                .builds
                .get(name)
                .cloned()
                .ok_or(crate::Error("controlled_read_binding"))?;
            let runtime = read_owned(&self.disk.root.join(format!("runtime-{name}.json")))?;
            // Read scopes enroll only physically available native receipts.
            // Future execution/cancel request selection remains in the separate
            // execution profile; it is not receipt or termination evidence.
            let admitted = !runtime["admit_receipt"].is_null();
            let cancelled = !runtime["cancel_receipt"].is_null();
            let mask = usize::from(admitted) + 2 * usize::from(cancelled);
            let key = (index * 3 + header.assignment_revision as usize - 1) * 4 + mask;
            if self.reads.profiles[key].get().is_none() {
                let attempt = AttemptSelection {
                    reserve: runtime["reserve_request"].clone(),
                    admit: admitted.then(|| runtime["admit_request"].clone()),
                    cancellations: if cancelled {
                        vec![runtime["cancel_request"].clone()]
                    } else {
                        vec![]
                    },
                    source_manifest_ref: serde_json::from_value(
                        runtime["source_manifest_ref"].clone(),
                    )?,
                };
                let manifest = attempt.source_manifest_ref.clone();
                let profile = try_runtime_profile_with_attempt(
                    &self.disk.root,
                    engine.caller().workspace.clone(),
                    name,
                    controlled_producer(),
                    Some(build),
                    |inner| t::controlled_reader_with_deadline(inner, reader.clone()),
                    Some(attempt),
                )?;
                require(
                    self.reads.profiles[key].set((profile, manifest)).is_ok(),
                    "controlled_read_duplicate",
                )?;
            }
            budget.check()?;
            self.reads.active[index].set(key);
            Ok(())
        };
        select().map_err(|error| {
            eprintln!("CONTROLLED_READ_SELECTION error={}", error.code());
            Error::new(match error.code() {
                "controlled_read_binding" => Reason::BindingMismatch,
                "team_reader_deadline" | "team_reader_unqualified" => Reason::ProfileUnqualified,
                _ => Reason::NativeUnknown,
            })
        })
    }
    fn apply(
        &mut self,
        engine: &mut NativeCoordination,
        raw: &[u8],
        budget: &EffectBudget,
    ) -> NativeResult<MutationReport> {
        let request: Request =
            serde_json::from_slice(raw).map_err(|_| Error::new(Reason::BindingMismatch))?;
        let bind = request.request_id.starts_with("linked-bind-");
        let declare = request.request_id.starts_with("linked-declare-");
        if bind && self.fault == 47 {
            witness(&self.disk.root, "k-bind-refused")
                .map_err(|_| Error::new(Reason::StorageUncertain))?;
            return Err(Error::new(Reason::StorageUncertain));
        }
        if bind && self.fault == 42 {
            witness(&self.disk.root, "before-k-bind")
                .map_err(|_| Error::new(Reason::StorageUncertain))?;
            self.stop_boundary(budget)?;
        }
        let result =
            t::CoordinationPort::apply(&mut ControllerJournal(&self.disk), engine, raw, budget)?;
        if (bind && self.fault == 40) || (declare && self.fault == 41) {
            witness(
                &self.disk.root,
                if bind {
                    "after-k-bind"
                } else {
                    "after-k-declare"
                },
            )
            .map_err(|_| Error::new(Reason::StorageUncertain))?;
            self.stop_boundary(budget)?;
        }
        if (bind && self.fault == 46) || (declare && self.fault == 48) {
            witness(
                &self.disk.root,
                if bind {
                    "source-loss-after-k-bind"
                } else {
                    "source-loss-before-t-confirm"
                },
            )
            .map_err(|_| Error::new(Reason::StorageUncertain))?;
            fs::write(
                self.disk.root.join("a/a"),
                b"revoked original selected source",
            )
            .unwrap();
        }
        Ok(result)
    }
    fn import(
        &mut self,
        engine: &mut NativeCoordination,
        header: ImportHeader,
        proof: &VerifiedNativeEvidence,
        budget: &EffectBudget,
    ) -> NativeResult<MutationReport> {
        t::CoordinationPort::import(
            &mut ControllerJournal(&self.disk),
            engine,
            header,
            proof,
            budget,
        )
    }
    fn service(
        &mut self,
        engine: &mut NativeCoordination,
        request: &Request,
        grant: SemanticAuthorization<'_>,
        budget: &EffectBudget,
    ) -> NativeResult<MutationReport> {
        let result = t::CoordinationPort::service(
            &mut ControllerJournal(&self.disk),
            engine,
            request,
            grant,
            budget,
        );
        if let Err(error) = &result {
            eprintln!(
                "CONTROLLED_SCRIPTED_SERVICE request={} reason={:?}",
                request.request_id, error.reason
            );
        }
        result
    }
}
impl Publisher {
    fn selected(selected: &Selected) -> Self {
        Self {
            disk: selected.disk.clone(),
            reads: selected.reads.clone(),
            readers: selected.readers.clone(),
            builds: selected.builds.clone(),
            fault: selected.fault,
            semantic_origin: Instant::now(),
            semantic_trace: vec![],
            semantic_entries: vec![],
            semantic_owner: selected.selection_owner.clone(),
        }
    }
    fn stop_boundary(&self, budget: &EffectBudget) -> NativeResult<()> {
        fs::write(
            self.disk.root.join("normal-selection-stop"),
            b"close the original endpoint at this boundary",
        )
        .unwrap();
        loop {
            budget
                .check()
                .map_err(|_| Error::new(Reason::StorageUncertain))?;
            std::thread::sleep(Duration::from_millis(1));
        }
    }
}

struct Selected {
    selected_domain: crate::coordination::native::authority_domain::DomainCapability,
    disk: DiskInventory,
    batch: SelectedBatchAuthority,
    budget: ArtifactBudget,
    stores: BTreeMap<String, Rc<RefCell<ArtifactStore>>>,
    readers: Vec<Arc<t::ReaderDeadline>>,
    builds: BTreeMap<String, ExactRef>,
    script: std::collections::VecDeque<String>,
    fault: u64,
    revoke: Rc<Cell<bool>>,
    switch: Rc<Cell<bool>>,
    reads: Rc<ReadProfiles>,
    rework: Option<t::NormalSelection>,
    historical: BTreeMap<String, HistoricalInput>,
    selection_owner: Option<Rc<crate::coordination::native::ControllerSelectionRevocation>>,
    install_probe: Option<Box<dyn FnMut(&str) -> crate::Result<()>>>,
    approvals: approvals::Record,
    used_approvals: std::collections::BTreeSet<String>,
    queued_delegate: Option<t::QueuedDelegation>,
    queue_revoker: Option<Arc<t::QueuedCancelPort>>,
    queued_reads: Option<crate::read_fs::observed::Observation>,
    queued_plans: Option<Value>,
}
struct HistoricalInput {
    runtime: Value,
    profile: Value,
    root: File,
}
fn selected_batches(catalog: &Value) -> Vec<SelectedBatchAuthority> {
    catalog["batches"]
        .as_array()
        .unwrap()
        .iter()
        .map(|b| {
            let vector: c::wire::AuthorizedVector =
                serde_json::from_value(b["vector"].clone()).unwrap();
            let pins: Vec<_> = vector
                .roles
                .iter()
                .zip(b["pins"].as_array().unwrap())
                .map(|(role, p)| RolePin {
                    role: role.clone(),
                    owner_ref: serde_json::from_value(p["owner_ref"].clone()).unwrap(),
                    ticket_revision: p["ticket_revision"].as_u64().unwrap(),
                    scope_ref: serde_json::from_value(p["scope_ref"].clone()).unwrap(),
                    profile_ref: serde_json::from_value(p["profile_ref"].clone()).unwrap(),
                })
                .collect();
            SelectedBatchAuthority::provision(
                serde_json::from_value(b["batch"].clone()).unwrap(),
                vector,
                serde_json::from_value(b["batch_ref"].clone()).unwrap(),
                pins.try_into().unwrap(),
                &Approval,
            )
            .unwrap()
        })
        .collect()
}
struct LinkedHistory {
    selected_domain: crate::coordination::native::authority_domain::DomainCapability,
    disk: DiskInventory,
    scope: crate::coordination::native::LinkedSelectionScope,
    diagnostic_calls: Cell<u64>,
    diagnostic_extra: Cell<u8>,
}
#[derive(Default)]
struct DeferredLinkedHistory(RefCell<Option<Rc<dyn t::LinkedHistorySource>>>);
impl t::LinkedHistorySource for DeferredLinkedHistory {
    fn history(
        &self,
        edge: &t::SelectedPlanLineage,
        guard: &WorkspaceGuard,
        unit: &t::ControlUnit,
    ) -> crate::Result<crate::coordination::native::LinkedSelectionProof> {
        let source = self
            .0
            .borrow()
            .clone()
            .ok_or(crate::Error("controlled_native_scope_not_ready"))?;
        source.history(edge, guard, unit)
    }
    fn history_settlement(
        &self,
        edge: &t::SelectedPlanLineage,
        guard: &WorkspaceGuard,
        unit: &t::ControlUnit,
    ) -> crate::Result<crate::coordination::native::LinkedSelectionProof> {
        let source = self
            .0
            .borrow()
            .clone()
            .ok_or(crate::Error("controlled_native_scope_not_ready"))?;
        source.history_settlement(edge, guard, unit)
    }
}
fn normal_rework_selection(
    root: &Path,
    plan: &t::Plan,
    domain: &crate::coordination::native::authority_domain::DomainCapability,
) -> crate::Result<t::NormalSelection> {
    let budget = EffectBudget::new(
        Instant::now() + Duration::from_secs(3),
        Arc::new(AtomicBool::new(false)),
    )?;
    let (selected, engine) = Selected::restore(root, domain.fork()?, Some(&budget))?;
    let deferred = Rc::new(DeferredLinkedHistory::default());
    let config = normal_rework_config(root, plan, deferred.clone())?;
    *deferred.0.borrow_mut() = Some(Rc::new(LinkedHistory {
        selected_domain: domain.fork()?,
        disk: selected.disk.clone(),
        scope: config.request.scope.clone(),
        diagnostic_calls: Cell::new(0),
        diagnostic_extra: Cell::new(0),
    }));
    drop(engine);
    Ok(config)
}
/// Bootstrap selection DATA only. Its history source refuses until K is ready.
fn normal_rework_config(
    root: &Path,
    plan: &t::Plan,
    history: Rc<dyn t::LinkedHistorySource>,
) -> crate::Result<t::NormalSelection> {
    let catalog = read_owned(&root.join("owned-inventory-evidence/catalog.json"))?;
    let batches = catalog["batches"]
        .as_array()
        .ok_or(crate::Error("controlled_rework_inventory"))?;
    require(
        batches.len() == 2 && json!(plan.batch_ref) == batches[0]["batch_ref"],
        "controlled_rework_inventory",
    )?;
    let pins = |batch: &Value| -> crate::Result<Vec<RolePin>> {
        let vector: c::wire::AuthorizedVector = serde_json::from_value(batch["vector"].clone())?;
        let data = batch["pins"]
            .as_array()
            .ok_or(crate::Error("controlled_rework_inventory"))?;
        require(
            vector.roles.len() == 4 && data.len() == 4,
            "controlled_rework_inventory",
        )?;
        vector
            .roles
            .into_iter()
            .zip(data)
            .map(|(role, p)| {
                Ok(RolePin {
                    role,
                    owner_ref: serde_json::from_value(p["owner_ref"].clone())?,
                    ticket_revision: p["ticket_revision"]
                        .as_u64()
                        .ok_or(crate::Error("controlled_rework_inventory"))?,
                    scope_ref: serde_json::from_value(p["scope_ref"].clone())?,
                    profile_ref: serde_json::from_value(p["profile_ref"].clone())?,
                })
            })
            .collect()
    };
    let old = pins(&batches[0])?;
    let new = pins(&batches[1])?;
    let old_batch: c::wire::Batch = serde_json::from_value(batches[0]["batch"].clone())?;
    let new_batch: c::wire::Batch = serde_json::from_value(batches[1]["batch"].clone())?;
    let mut replacement = plan.clone();
    replacement.batch_ref = serde_json::from_value(batches[1]["batch_ref"].clone())?;
    replacement.authorized_batch_vector_ref = new_batch.authorized_batch_vector_ref.clone();
    replacement.selection_authority_ref = rf("explicit-controlled-rework-selection");
    let pin = &new[3];
    replacement.roles[3].caller = pin.role.caller.clone();
    replacement.roles[3].keys = t::RoleKeys {
        reserve: "reserve-d-rework".into(),
        admit: "admit-d-rework".into(),
        cancel: "cancel-d-rework".into(),
    };
    let scope = crate::coordination::native::LinkedSelectionScope {
        old_batch_ref: serde_json::from_value(batches[0]["batch_ref"].clone())?,
        old_vector_ref: old_batch.authorized_batch_vector_ref,
        new_batch_ref: replacement.batch_ref.clone(),
        new_vector_ref: new_batch.authorized_batch_vector_ref,
        predecessor: old[3].role.caller.clone(),
        replacement: pin.role.caller.clone(),
        unaffected: old[..3].to_vec(),
    };
    let declaration = DeclareSlot {
        caller: pin.role.caller.clone(),
        purpose: types::Purpose::Verify,
        owner_ref: pin.owner_ref.clone(),
        ticket_ref: pin.role.task_ref.clone(),
        ticket_revision: pin.ticket_revision,
        scope_ref: pin.scope_ref.clone(),
        profile_ref: pin.profile_ref.clone(),
        previous_attempt_id: Some(scope.predecessor.attempt_id.clone()),
        selection: None,
    };
    Ok(t::NormalSelection {
        plans: vec![plan.clone(), replacement],
        request: t::LinkedSelectionRequest {
            scope: scope.clone(),
            declaration,
        },
        history,
    })
}
impl t::LinkedHistorySource for LinkedHistory {
    fn history_settlement(
        &self,
        edge: &t::SelectedPlanLineage,
        guard: &WorkspaceGuard,
        unit: &t::ControlUnit,
    ) -> crate::Result<crate::coordination::native::LinkedSelectionProof> {
        self.history(edge, guard, unit)
    }
    fn history(
        &self,
        edge: &t::SelectedPlanLineage,
        guard: &WorkspaceGuard,
        unit: &t::ControlUnit,
    ) -> crate::Result<crate::coordination::native::LinkedSelectionProof> {
        edge.matches_scope(&self.scope)?;
        unit.check()?;
        if read_owned(&self.disk.root.join("normal-operator.json"))?["fault"] == 45 {
            witness(&self.disk.root, "historical-confirmation-unavailable")?;
            return Err(crate::Error("controlled_history_unavailable"));
        }
        // Historical proof reloads the independent durable inventory under the
        // caller's guard; bootstrap budget counts are not a current K witness.
        let started = Instant::now();
        let call = self.diagnostic_calls.get().saturating_add(1);
        self.diagnostic_calls.set(call);
        let mut phase = "catalog";
        let mut evidence_us = 0;
        let mut evidence_remaining_ms = None;
        let mut proof_us = 0;
        let mut proof_remaining_ms = None;
        let mut native_reason = None;
        let result = (|| {
            let catalog = self.disk.catalog()?;
            phase = "evidence";
            let evidence_started = Instant::now();
            let evidence = self.disk.evidence();
            evidence_us = evidence_started.elapsed().as_micros();
            evidence_remaining_ms = Some(
                unit.deadline()
                    .saturating_duration_since(Instant::now())
                    .as_millis(),
            );
            let evidence = evidence?;
            phase = "provision";
            let budget =
                ArtifactBudget::provision_inventory(guard, read_counts(&evidence["budget"]))?;
            let caller = TrustedCoordinationCaller::provision(
                guard,
                self.selected_domain.fork()?,
                "authority".into(),
                serde_json::from_value(catalog["workspace"].clone())?,
                selected_batches(&catalog),
                Box::new(Host {
                    profiles: vec![],
                    sources: vec![],
                    authorized: Rc::new(Cell::new(true)),
                    twin: None,
                    choice: Rc::new(ProfileChoice::default()),
                }),
                Box::new(self.disk.clone()),
                budget,
            )?;
            phase = "proof";
            let proof_started = Instant::now();
            let proof = (|| {
                NativeCoordination::provision(caller)
                    .controller_linked_history_with_guard(
                        self.scope.clone(),
                        guard,
                        &EffectBudget::new(unit.deadline(), unit.stop().flag())?,
                    )
                    .map_err(|error| {
                        native_reason = Some(error.reason);
                        crate::Error("team_controller_native_unknown")
                    })
            })();
            proof_us = proof_started.elapsed().as_micros();
            proof_remaining_ms = Some(
                unit.deadline()
                    .saturating_duration_since(Instant::now())
                    .as_millis(),
            );
            proof
        })();
        let relevant = result.is_err() || evidence_us >= 10_000 || proof_us >= 10_000;
        if let Some(backend) = self.disk.backend.load_diagnostic_context()
            && (call <= 8 || (relevant && self.diagnostic_extra.get() < 8))
        {
            if call > 8 {
                self.diagnostic_extra.set(self.diagnostic_extra.get() + 1);
            }
            eprintln!(
                "T_LINKED_HISTORY pid={} backend={backend} reader_context=linked_history phase={phase} evidence_us={evidence_us} evidence_remaining_ms={evidence_remaining_ms:?} proof_us={proof_us} proof_remaining_ms={proof_remaining_ms:?} total_us={} status={} reason={:?} native_reason={native_reason:?}",
                std::process::id(),
                started.elapsed().as_micros(),
                if result.is_ok() { "ok" } else { "error" },
                result
                    .as_ref()
                    .err()
                    .map(|error: &crate::Error| error.code())
            );
        }
        result
    }
}
impl Selected {
    fn restore(
        root: &Path,
        selected_domain: crate::coordination::native::authority_domain::DomainCapability,
        reporting: Option<&EffectBudget>,
    ) -> crate::Result<(Self, NativeCoordination)> {
        let deferred = reporting.is_some() || std::env::var_os("COVEN_T_FINALIZATION_FD").is_some();
        Self::restore_deferred(root, selected_domain, reporting, deferred)
    }
    fn restore_deferred(
        root: &Path,
        selected_domain: crate::coordination::native::authority_domain::DomainCapability,
        reporting: Option<&EffectBudget>,
        deferred: bool,
    ) -> crate::Result<(Self, NativeCoordination)> {
        let domain_pin = selected_domain.admit()?;
        if let Some(budget) = reporting {
            budget.check()?;
        }
        let guard = match reporting {
            Some(budget) => budget.guard(root)?,
            None => WorkspaceGuard::existing(root, Duration::ZERO)?,
        };
        let disk = DiskInventory::restore(root, &root.join("owned-inventory-evidence"))?;
        let catalog = disk.catalog().unwrap();
        let approvals = approvals::Record::restore(root, &catalog)?;
        let evidence = disk.evidence().unwrap();
        let budget =
            ArtifactBudget::provision_inventory(&guard, read_counts(&evidence["budget"])).unwrap();
        let batches = selected_batches(&catalog);
        let current = read_owned(&root.join("normal-current-plan.json")).ok();
        let selected_batch = current
            .as_ref()
            .and_then(|p| {
                batches
                    .iter()
                    .find(|b| json!(b.batch_ref) == p["batch_ref"])
            })
            .unwrap_or(&batches[0])
            .clone();
        let plans = read_owned(&root.join("flow-plans.json"))?;
        let sources = ["a", "b", "c", "d"]
            .into_iter()
            .filter(|name| !plans[*name].is_null())
            .map(|name| {
                try_selected_for(
                    root,
                    name,
                    &plans[name],
                    &selected_batch.pins[["a", "b", "c", "d"]
                        .iter()
                        .position(|n| *n == name)
                        .unwrap()]
                    .role
                    .caller,
                )
            })
            .collect::<crate::Result<Vec<_>>>()?;
        let caller = TrustedCoordinationCaller::provision(
            &guard,
            selected_domain.fork()?,
            "authority".into(),
            serde_json::from_value(catalog["workspace"].clone()).unwrap(),
            batches,
            Box::new(Host {
                profiles: vec![],
                sources,
                authorized: Rc::new(Cell::new(true)),
                twin: None,
                choice: Rc::new(ProfileChoice::default()),
            }),
            Box::new(disk.clone()),
            budget.clone(),
        )
        .unwrap();
        drop(guard);
        let builds =
            serde_json::from_value(read_owned(&root.join("normal-builds.json")).unwrap()).unwrap();
        let operator = read_owned(&root.join("normal-operator.json"))?;
        let script = serde_json::from_value(operator["commands"].clone())?;
        let mut selected = Self {
            selected_domain,
            disk,
            batch: selected_batch,
            budget,
            stores: BTreeMap::new(),
            readers: t::controlled_unenrolled_readers(),
            builds,
            script,
            fault: operator["fault"].as_u64().unwrap_or(0),
            revoke: Rc::new(Cell::new(false)),
            switch: Rc::new(Cell::new(false)),
            reads: Rc::new(ReadProfiles::new()),
            rework: None,
            historical: BTreeMap::new(),
            selection_owner: None,
            install_probe: None,
            approvals,
            used_approvals: std::collections::BTreeSet::new(),
            queued_delegate: None,
            queue_revoker: None,
            queued_reads: None,
            queued_plans: None,
        };
        let mut engine = NativeCoordination::provision(caller);
        if !deferred {
            selected.install(
                &mut engine,
                None,
                Instant::now() + Duration::from_secs(3),
                false,
                None,
                false,
            )?;
        }
        if let Some(budget) = reporting {
            budget.check()?;
        }
        domain_pin.check()?;
        Ok((selected, engine))
    }
    fn state(&self, engine: &NativeCoordination) -> State {
        store::load(engine.caller()).unwrap().state
    }
    fn install(
        &mut self,
        engine: &mut NativeCoordination,
        consent: Option<Value>,
        deadline: Instant,
        publish_selection: bool,
        unit: Option<&t::ControlUnit>,
        historical: bool,
    ) -> crate::Result<()> {
        let domain = self.selected_domain.admit()?;
        if let Some(revoker) = &self.queue_revoker {
            revoker.cancel();
        }
        if let Some(owner) = &self.selection_owner {
            owner.invalidate();
        }
        engine.caller().host.controller_retire_semantic_selection();
        if let Some(probe) = &mut self.install_probe {
            domain.callback(|| probe("construction"))?;
        }
        let root = &self.disk.root;
        let initial_delegate = self
            .queued_delegate
            .clone()
            .filter(|_| self.selection_owner.is_none());
        let initial_capture = if initial_delegate.is_some() {
            let unit = unit.ok_or(crate::Error("dispatcher_original_install_unit"))?;
            let capture =
                crate::read_fs::observed::Capture::begin(unit.deadline(), unit.stop().flag())?;
            t::OriginalQueuedEnrollment::observe_original_inputs(
                root,
                &initial_delegate.as_ref().unwrap().inventory,
                unit,
            )?;
            Some(capture)
        } else {
            None
        };
        let plans = read_owned(&root.join("flow-plans.json")).unwrap();
        let sources: Vec<_> = ["a", "b", "c", "d"]
            .into_iter()
            .filter(|name| !historical && !plans[*name].is_null())
            .map(|name| try_selected_for(root, name, &plans[name], &self.caller(name)))
            .collect::<crate::Result<Vec<_>>>()?;
        for source in &sources {
            let path = root.join(format!("runtime-{}.json", source.caller.assignment_id));
            let mut runtime = read_owned(&path).unwrap();
            let changed = runtime["source_manifest_ref"] != json!(source.resolved.manifest_ref());
            runtime["source_manifest_ref"] = json!(source.resolved.manifest_ref());
            if publish_selection && changed {
                if let Some(probe) = &mut self.install_probe {
                    domain.callback(|| probe("manifest"))?;
                }
                write_owned(&path, &runtime);
            }
        }
        let mut profiles = vec![];
        for (index, name) in ["a", "b", "c", "d"].iter().enumerate() {
            let existing = self.readers.get(index).cloned();
            let mut enrolled = None;
            let runtime = read_owned(&root.join(format!("runtime-{name}.json")))?;
            let attempt = if historical {
                let original = self
                    .historical
                    .get(*name)
                    .ok_or(crate::Error("controlled_historical_input_unavailable"))?;
                require(
                    original.runtime["reserve_request"]["caller"] == json!(self.caller(name)),
                    "controlled_historical_caller",
                )?;
                Some(AttemptSelection {
                    reserve: original.runtime["reserve_request"].clone(),
                    admit: (!original.runtime["admit_request"].is_null())
                        .then(|| original.runtime["admit_request"].clone()),
                    cancellations: if runtime["cancel_request"].is_null() {
                        vec![]
                    } else {
                        vec![runtime["cancel_request"].clone()]
                    },
                    source_manifest_ref: serde_json::from_value(
                        original.runtime["source_manifest_ref"].clone(),
                    )?,
                })
            } else {
                None
            };
            let profile = try_runtime_profile_with_attempt(
                root,
                engine.caller().workspace.clone(),
                name,
                controlled_producer(),
                Some(self.builds[*name].clone()),
                |inner| {
                    let (reader, proof) = match existing {
                        Some(proof) => (
                            t::controlled_reader_with_deadline(inner, proof.clone()),
                            proof,
                        ),
                        None => t::controlled_reader(inner),
                    };
                    if let Some(unit) = unit {
                        proof.controlled_enroll_with_stop(deadline, unit.stop().flag());
                    } else {
                        proof.controlled_enroll(deadline);
                    }
                    enrolled = Some(proof);
                    reader
                },
                attempt,
            )?;
            if historical {
                let original = &self.historical[*name];
                require(
                    profile.profile_ref() == &original.profile
                        && identity(&original.root)? == profile.store_binding().root_identity,
                    "controlled_historical_profile",
                )?;
            } else {
                self.historical.insert(
                    (*name).into(),
                    HistoricalInput {
                        runtime,
                        profile: profile.profile_ref().clone(),
                        root: File::open(root.join(format!("store-{name}")))?,
                    },
                );
            }
            if self.readers.len() <= index {
                self.readers.push(enrolled.unwrap());
            }
            profiles.push((self.caller(name), profile));
        }
        let source_b = if historical {
            None
        } else {
            Some(try_selected_for(root, "a", &plans["a"], &self.caller("a"))?)
        };
        let base = FlowHost {
            epoch: crate::coordination::native::ControllerSelectionGeneration::new(),
            profiles,
            sources,
            stores: self.stores.clone(),
            consent: EffectConsent(vec![]),
            authorized: Rc::new(Cell::new(true)),
        };
        let owner;
        let host: Box<dyn CoordinationHost> = if historical {
            // Historical cancel/read selection uses the exact runtime requests
            // frozen before drift, never a newly resolved execution context.
            owner = base.epoch.revocation();
            Box::new(base)
        } else {
            let epoch = crate::coordination::native::ControllerSelectionGeneration::new();
            owner = epoch.revocation();
            Box::new(ControllerHost {
                epoch,
                base: Box::new(base),
                consent: ControllerConsent {
                    request: consent.unwrap_or(Value::Null),
                    identity: crate::coordination::native::ConsentIdentity::controlled(),
                    generation: crate::coordination::native::ConsentGeneration::controlled(),
                    expires: 240010,
                },
                clock: Rc::new(Cell::new(10)),
                advance: Rc::new(Cell::new(None)),
                revoke: self.revoke.clone(),
                switch: self.switch.clone(),
                use_b: Cell::new(false),
                source_b: source_b.unwrap(),
            })
        };
        // This test-only registry replacement invalidates the prior generation.
        // No caller budget, journal or proof is recreated here.
        let old = engine.caller();
        let guard = match unit {
            Some(unit) => unit.guard(root)?,
            None => WorkspaceGuard::existing(root, Duration::ZERO)?,
        };
        let placeholder = NativeCoordination::provision(
            TrustedCoordinationCaller::provision(
                &guard,
                old.domain.fork()?,
                old.authority.clone(),
                old.workspace.clone(),
                old.batches.clone(),
                Box::new(Host {
                    profiles: vec![],
                    sources: vec![],
                    authorized: Rc::new(Cell::new(false)),
                    twin: None,
                    choice: Rc::new(ProfileChoice::default()),
                }),
                Box::new(self.disk.clone()),
                old.budget.clone(),
            )
            .unwrap(),
        );
        if let Some(capture) = initial_capture {
            let consumed = capture.finish()?;
            initial_delegate
                .as_ref()
                .unwrap()
                .validate_consumed(&consumed, unit.unwrap())?;
        }
        let mut caller = std::mem::replace(engine, placeholder).into_caller();
        caller.host.replace_inner(Box::new(ReadHost {
            base: host,
            reads: self.reads.clone(),
        }));
        caller.qualify_directory_host();
        *engine = NativeCoordination::provision(caller);
        self.selection_owner = Some(Rc::new(owner));
        drop(guard);
        domain.check()
    }
    fn caller(&self, name: &str) -> Caller {
        self.batch
            .pins
            .iter()
            .find(|p| p.role.caller.assignment_id == name)
            .unwrap()
            .role
            .caller
            .clone()
    }
    fn result_store(
        &mut self,
        name: &str,
        engine: &NativeCoordination,
        body: &str,
        unit: &t::ControlUnit,
    ) -> crate::Result<()> {
        let domain = self.selected_domain.admit()?;
        let root = &self.disk.root;
        let reference = ExactRef {
            id: format!("result-{name}"),
            sha256: codec::bytes_hash(body.as_bytes()),
        };
        let guard = unit.guard(root)?;
        let raw = ArtifactStore::provision_guarded(
            &guard,
            engine.caller().workspace.clone(),
            &format!("flow-{name}"),
            vec![SelectedRaw {
                reference: reference.clone(),
                bytes: body.len(),
            }],
            self.budget.clone(),
            self.selected_domain.raw_pin().fork()?,
        )
        .unwrap();
        self.stores.insert(name.into(), Rc::new(RefCell::new(raw)));
        let directory = format!("state/coordination-native-v1/raw-flow-{name}");
        let mut catalog = self.disk.catalog().unwrap();
        catalog["raw_selections"].as_array_mut().unwrap().push(json!({"directory":directory,"directory_identity":stamp(&root.join(&directory)),"leaf":format!("{directory}/0.raw"),"reference":reference,"bytes":body.len()}));
        write_owned(&self.disk.directory.join("catalog.json"), &catalog);
        let mut evidence = self.disk.evidence().unwrap();
        evidence["catalog_sha256"] = json!(codec::bytes_hash(&encode(&catalog).unwrap()));
        evidence["budget"] = counts(self.budget.inventory(&guard).unwrap());
        self.disk.save(&evidence);
        domain.check()
    }
}

impl t::NormalInputs for Selected {
    fn queued_delegate(
        &mut self,
        plan: &t::Plan,
        delegation: &t::QueuedDelegation,
        engine: &mut NativeCoordination,
        unit: &t::ControlUnit,
    ) -> crate::Result<()> {
        require(
            self.queued_delegate.is_none(),
            "dispatcher_delegate_already_selected",
        )?;
        let consumed = self
            .queued_reads
            .take()
            .ok_or(crate::Error("dispatcher_restore_observation_absent"))?;
        delegation.validate_consumed(&consumed, unit)?;
        self.approvals.validate_queued_policy(delegation)?;
        require(
            delegation.root == self.disk.root
                && delegation.workspace == plan.workspace_binding
                && delegation.authority == plan.coordination_authority_id,
            "dispatcher_delegate_scope",
        )?;
        self.queued_plans = Some(crate::native_delivery::parse_json(
            consumed.file_bytes(&self.disk.root.join("flow-plans.json"))?,
        )?);
        self.queued_delegate = Some(delegation.clone());
        self.install(engine, None, unit.deadline(), false, Some(unit), false)?;
        unit.check()?;
        Ok(())
    }
    fn controlled_selection_fault(&self) -> u64 {
        self.fault
    }
    fn controlled_selection(&self) -> Option<t::NormalSelection> {
        self.rework.clone()
    }
    fn current_plan(&mut self, plan: &t::Plan, unit: &t::ControlUnit) -> crate::Result<()> {
        unit.check()?;
        if let Some(expected) = &self.queued_plans {
            require(
                read_owned(&self.disk.root.join("flow-plans.json"))? == *expected,
                "dispatcher_unapproved_planned_inputs",
            )?;
        }
        if self.disk.root.join("operator-plan-recheck").exists() {
            if self.fault == 116 {
                return Err(crate::Error("controlled_current_plan_unavailable"));
            }
            if self.fault == 119 {
                self.selection_owner.as_ref().unwrap().invalidate();
            }
        }
        if plan.batch_ref != self.batch.batch_ref {
            // The selected registry is retired by its actual owner before any
            // applicability/batch/manifest construction or publication changes.
            if let Some(owner) = &self.selection_owner {
                owner.invalidate();
            }
            let selection = self
                .rework
                .as_ref()
                .ok_or(crate::Error("controlled_unselected_plan"))?;
            require(plan == &selection.plans[1], "controlled_unselected_plan")?;
            let batches = selected_batches(&self.disk.catalog()?);
            self.batch = batches
                .into_iter()
                .find(|b| b.batch_ref == plan.batch_ref)
                .ok_or(crate::Error("controlled_unselected_plan"))?;
            let path = self.disk.root.join("runtime-d.json");
            let old = read_owned(&path)?;
            let mut replacement =
                read_owned(&self.disk.root.join("normal-replacement-runtime.json"))?;
            replacement["historical_receipts"] = json!([old["reserve_receipt"]]);
            write_owned(&path, &replacement);
            write_owned(
                &self.disk.root.join("normal-current-plan.json"),
                &serde_json::to_value(plan)?,
            );
        }
        Ok(())
    }
    fn linked_selection(
        &mut self,
        _: &t::Plan,
        unit: &t::ControlUnit,
    ) -> crate::Result<t::LinkedSelectionRequest> {
        if self.fault == 33 {
            witness(&self.disk.root, "source-loss-before-t-stage")?;
            fs::write(
                self.disk.root.join("a/a"),
                b"revoked original selected source",
            )?;
        }
        if self.fault == 44 {
            witness(&self.disk.root, "before-t-stage")?;
            fs::write(
                self.disk.root.join("normal-selection-stop"),
                b"before durable T stage",
            )?;
            loop {
                unit.check()?;
                std::thread::sleep(Duration::from_millis(1));
            }
        }
        for reader in &self.readers {
            reader.controlled_enroll_with_stop(unit.deadline(), unit.stop().flag());
        }
        self.rework
            .as_ref()
            .map(|s| s.request.clone())
            .ok_or(crate::Error("controlled_unselected_plan"))
    }
    fn control(
        &mut self,
        step: t::RunControl,
        engine: &mut NativeCoordination,
        revision: u64,
        now: u64,
        unit: &t::ControlUnit,
    ) -> crate::Result<Request> {
        // Bind/declaration are new bounded K calls, not continuations of the
        // pre-latch fixture construction window. Keep every nested reader on
        // this call's original deadline and stop flag.
        for reader in &self.readers {
            reader.controlled_enroll_with_stop(unit.deadline(), unit.stop().flag());
        }
        let control = match step {
            t::RunControl::Bind => Control::BindBatch(BindBatch {
                batch_ref: self.batch.batch_ref.clone(),
                authorized_batch_vector_ref: self.batch.batch.authorized_batch_vector_ref.clone(),
                previous_batch_ref: None,
                freshness_ms: 240000,
            }),
            t::RunControl::Declare(index) => {
                let pin = &self.batch.pins[index];
                let name = pin.role.caller.assignment_id.as_str();
                let plans = read_owned(&self.disk.root.join("flow-plans.json"))?;
                let selection = if matches!(name, "a" | "b") {
                    Some(selection_for(
                        &selected(&self.disk.root, name, &plans[name]),
                        None,
                        None,
                    ))
                } else {
                    None
                };
                Control::DeclareSlot(Box::new(DeclareSlot {
                    caller: pin.role.caller.clone(),
                    purpose: match name {
                        "c" => types::Purpose::Compose,
                        "d" => types::Purpose::Verify,
                        _ => types::Purpose::Contribute,
                    },
                    owner_ref: pin.owner_ref.clone(),
                    ticket_ref: pin.role.task_ref.clone(),
                    ticket_revision: pin.ticket_revision,
                    scope_ref: pin.scope_ref.clone(),
                    profile_ref: pin.profile_ref.clone(),
                    previous_attempt_id: None,
                    selection,
                }))
            }
            t::RunControl::Finalize(index) => {
                engine.caller().host.controller_retire_semantic_selection();
                let name = ["a", "b", "c", "d"][index];
                let state = self.state(engine);
                let caller = self.caller(name);
                let old = state.slot(&caller).unwrap().revision;
                let vector = state
                    .composition(
                        &who("c"),
                        if name == "c" {
                            old + 1
                        } else {
                            state.slot(&who("c")).unwrap().revision
                        },
                    )
                    .unwrap();
                let vector_ref = ExactRef {
                    id: "composition".into(),
                    sha256: c_hash(c::ReportingDomain::CompositionVector, &vector)?,
                };
                let question = if name == "d" {
                    format!(
                        "Independently review full candidate {} against all selected requirements.",
                        String::from_utf8(encode(state.candidate.as_ref().unwrap())?).unwrap()
                    )
                } else {
                    "compose exact consumed contributions against unchanged requirements".into()
                };
                let mut plans = read_owned(&self.disk.root.join("flow-plans.json"))?;
                plans[name] = json!({"revision":old+1,"checked":now,"question":question});
                if let Some(expected) = &mut self.queued_plans {
                    require(
                        read_owned(&self.disk.root.join("flow-plans.json"))? == *expected,
                        "dispatcher_unapproved_planned_inputs",
                    )?;
                    expected[name] = plans[name].clone();
                }
                write_owned(&self.disk.root.join("flow-plans.json"), &plans);
                self.install(engine, None, unit.deadline(), true, Some(unit), false)?;
                let source = selected_for(&self.disk.root, name, &plans[name], &caller);
                Control::FinalizeSlot(Box::new(FinalizeSlot {
                    caller,
                    expected_assignment_revision: old,
                    selection: selection_for(
                        &source,
                        Some(vector_ref),
                        if name == "d" { state.candidate } else { None },
                    ),
                }))
            }
        };
        Ok(req(
            &format!("normal-control-{step:?}"),
            revision,
            now,
            control,
        ))
    }
    fn effect(
        &mut self,
        index: usize,
        operation: PilotOperation,
        engine: &mut NativeCoordination,
        now: u64,
        unit: &t::ControlUnit,
    ) -> crate::Result<t::NativeInput> {
        if operation == PilotOperation::Cancel && self.fault == 10 {
            return Err(crate::Error("controlled_cleanup_input_unavailable"));
        }
        let name = ["a", "b", "c", "d"][index];
        let caller = self.caller(name);
        if operation != PilotOperation::Reserve {
            engine.caller().host.controller_retire_semantic_selection();
        }
        if self.fault == 43
            && index == 3
            && operation == PilotOperation::Reserve
            && caller.attempt_id == "d-2"
        {
            witness(
                &self.disk.root,
                "after-t-confirm-before-replacement-reserve",
            )?;
            fs::write(
                self.disk.root.join("normal-selection-stop"),
                b"confirmed selection before fresh replacement claim",
            )?;
            loop {
                unit.check()?;
                std::thread::sleep(Duration::from_millis(1));
            }
        }
        let path = self.disk.root.join(format!("runtime-{name}.json"));
        let mut runtime = read_owned(&path)?;
        if operation == PilotOperation::Admit {
            let vectors: Value = serde_json::from_str(include_str!(
                "../../coordination/pilot-contract-v1-vectors.json"
            ))?;
            let state = self.state(engine);
            let slot = state.slot(&caller).unwrap();
            let source = engine.caller().host.sources(&caller, slot.revision, now)?;
            let mut request = vectors["chain"]["admit_request"].clone();
            request["caller"] = json!(caller);
            request["request_id"] = json!(
                self.rework
                    .as_ref()
                    .filter(|s| s.plans[1].batch_ref == self.batch.batch_ref)
                    .map(|s| s.plans[1].roles[index].keys.admit.clone())
                    .unwrap_or_else(|| format!("admit-{name}"))
            );
            request["payload"]["reservation_ref"] =
                runtime["observation"]["reservation_ref"].clone();
            request["payload"]["assignment_revision"] = json!(slot.revision);
            for key in ["context_utf8", "context_sha256", "inputs", "inputs_sha256"] {
                request["payload"][key] = source.resolved.packet()[key].clone();
            }
            request["payload"]["policy"] = policy(roots(&self.disk.root, name));
            runtime["admit_request"] = request;
            write_owned(&path, &runtime);
        }
        if operation == PilotOperation::Cancel {
            require(
                runtime["observation"].is_object(),
                "controlled_historical_cancel_unavailable",
            )?;
            let key = self
                .rework
                .as_ref()
                .filter(|s| s.plans[1].batch_ref == self.batch.batch_ref)
                .map(|s| s.plans[1].roles[index].keys.cancel.clone())
                .unwrap_or_else(|| format!("cancel-{name}"));
            runtime["cancel_request"] = json!({"contract":codec::CONTRACT,"operation":"cancel","caller":caller,"request_id":key,"payload":{"reservation_ref":runtime["observation"]["reservation_ref"],"execution_id":runtime["observation"]["execution_id"]}});
            write_owned(&path, &runtime);
        }
        let request = runtime[format!("{}_request", operation.name())].clone();
        let mut outcome = runtime.clone();
        if operation == PilotOperation::Admit {
            complete_runtime(name, &mut outcome)?;
            self.result_store(name, engine, outcome["body"].as_str().unwrap(), unit)?;
            if name == "a" && matches!(self.fault, 150 | 151) {
                outcome["result_seal"] = Value::Null;
                outcome["observation"]["state"] = json!("running");
                outcome["observation"]["authority_revision"] = json!(3);
                outcome["observation"]["local_termination"] = json!("not_observed");
                outcome["observation"]["result_ref"] = Value::Null;
                outcome["observation"]["terminal_cause"] = Value::Null;
                validate_runtime_publication(&outcome)?;
            }
        }
        if operation == PilotOperation::Cancel && runtime["observation"]["execution_id"].is_null() {
            let receipt = json!({"contract":codec::CONTRACT,"operation":"cancel","caller":caller,"request_id":request["request_id"],
                "request_sha256":codec::structured_hash("cancel",&request)?,"authority_revision":4,"outcome":"cancel_acknowledged","reason":null,
                "facts":{"reservation_ref":request["payload"]["reservation_ref"],"execution_id":null,"cancellation_id":format!("cancellation-{name}"),"local_termination":"observed_no_execution","capacity_released":true}});
            outcome["cancel_receipt"] = receipt.clone();
            outcome["observation"]["cancellation_ref"] =
                crate::coordination::wire::receipt_ref(&receipt)?;
            outcome["observation"]["state"] = json!("terminated");
            outcome["observation"]["local_termination"] = json!("observed_no_execution");
            outcome["observation"]["terminal_cause"] = json!("cancelled");
            outcome["observation"]["authority_revision"] = json!(5);
            outcome["observation"]["observed_at_unix_ms"] = json!(now);
            validate_runtime_publication(&outcome)?;
            let frozen = encode(&request)?;
            let outcome = encode(&outcome)?;
            let mut frame =
                File::create(self.disk.root.join(format!("normal-cancel-{name}.frame")))?;
            frame.write_all(&(frozen.len() as u32).to_be_bytes())?;
            frame.write_all(&frozen)?;
            frame.write_all(&(outcome.len() as u32).to_be_bytes())?;
            frame.write_all(&outcome)?;
            frame.sync_all()?;
        }
        self.install(
            engine,
            if operation == PilotOperation::Admit {
                Some(request.clone())
            } else {
                None
            },
            unit.deadline(),
            true,
            Some(unit),
            operation == PilotOperation::Cancel,
        )?;
        let publication = if operation == PilotOperation::Cancel {
            None
        } else {
            Some((
                fs::OpenOptions::new()
                    .write(true)
                    .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
                    .open(path)?,
                encode(&outcome)?,
            ))
        };
        let profile = engine
            .caller()
            .host
            .profile(&self.batch.pins[index].profile_ref)?;
        Ok(t::NativeInput {
            request,
            executable: if operation == PilotOperation::Cancel && self.fault == 11 {
                File::open("/dev/null")?
            } else {
                File::open(self.disk.root.join(format!("djinn-{name}")))?
            },
            source: profile.data().djinn_source_ref.clone(),
            build: self.builds[name].clone(),
            reader: self.readers[index].clone(),
            profile: self.batch.pins[index].profile_ref.clone(),
            source_manifest: self
                .state(engine)
                .slot(&caller)
                .ok()
                .and_then(|s| s.selection.as_ref().map(|v| v.source_manifest_ref.clone())),
            publication,
        })
    }
    fn operator(
        &mut self,
        gate: t::InputGate,
        engine: &NativeCoordination,
        revision: u64,
        now: u64,
        unit: &t::ControlUnit,
    ) -> crate::Result<Vec<t::OperatorCommand>> {
        if let Some(delegation) = &self.queued_delegate {
            delegation.validate_running_files(unit)?;
            self.approvals.validate_queued_policy(delegation)?;
            require(
                now >= delegation.from && now <= delegation.through,
                "dispatcher_original_policy_expired",
            )?;
        }
        let expected: &[&str] = match gate {
            t::InputGate::Contributions => &["input-review:consume:a", "input-review:consume:b"],
            t::InputGate::IndependentReview => &["independent-review:pass"],
            t::InputGate::HumanDecision => &["human-decision:accept"],
        };
        if self.script.len() < expected.len()
            || !self
                .script
                .iter()
                .zip(expected)
                .all(|(command, expected)| command == expected)
        {
            eprintln!(
                "CONTROLLED_OPERATOR_SETUP gate={gate:?} remaining={:?} expected={expected:?}",
                self.script
            );
            return Ok(vec![]);
        }
        for _ in expected {
            self.script.pop_front();
        }
        witness(
            &self.disk.root,
            match gate {
                t::InputGate::Contributions => "trusted-scripted-input-review",
                t::InputGate::IndependentReview => "trusted-scripted-independent-review",
                t::InputGate::HumanDecision => "trusted-scripted-human-decision",
            },
        )?;
        let guard = unit.guard(&self.disk.root)?;
        let state = self.state(engine);
        let batch = self.batch.batch_ref.clone();
        let mut commands = match gate {
            t::InputGate::Contributions => {
                let mut commands = vec![];
                for (i, name) in ["a", "b"].iter().enumerate() {
                    let b = service::binding(&state, &who(name)).unwrap();
                    let request = req(
                        &format!("operator-consume-{name}"),
                        revision + 2 * i as u64,
                        now,
                        Control::Consume(Consume {
                            caller: b.caller,
                            assignment_revision: b.assignment_revision,
                            seal_ref: b.seal_ref,
                            result_artifact_ref: b.result_artifact_ref,
                            source_manifest_ref: b.source_manifest_ref,
                        }),
                    );
                    let operator = rf("explicit-scripted-contribution-review");
                    let authority = self.approvals.freeze(
                        gate,
                        &request,
                        &state,
                        engine,
                        &batch,
                        &operator,
                        &mut self.used_approvals,
                        unit,
                    )?;
                    let grant = TrustedContributionReview::provision(
                        &guard,
                        engine.caller(),
                        batch.clone(),
                        operator,
                        authority,
                    )?;
                    commands.push(t::OperatorCommand::Consume(request, grant));
                }
                commands
            }
            t::InputGate::IndependentReview => {
                let vector = state
                    .slot(&who("c"))
                    .unwrap()
                    .selection
                    .as_ref()
                    .unwrap()
                    .composition_vector_ref
                    .clone()
                    .unwrap();
                let request = req(
                    "operator-pass",
                    revision,
                    now,
                    Control::Verify(Box::new(Verify {
                        candidate: state.candidate.clone().unwrap(),
                        verifier: service::binding(&state, &self.caller("d")).unwrap(),
                        composition_vector_ref: vector,
                        decision: ReviewDecision::Pass,
                        evidence_refs: vec![],
                    })),
                );
                let operator = rf("explicit-scripted-independent-review");
                let authority = self.approvals.freeze(
                    gate,
                    &request,
                    &state,
                    engine,
                    &batch,
                    &operator,
                    &mut self.used_approvals,
                    unit,
                )?;
                let grant = TrustedIndependentReview::provision(
                    &guard,
                    engine.caller(),
                    batch,
                    operator,
                    authority,
                )?;
                vec![t::OperatorCommand::Review(request, grant)]
            }
            t::InputGate::HumanDecision => {
                let history = store::load(engine.caller()).unwrap();
                let support = history.entries["operator-pass"]
                    .stage
                    .receipt
                    .as_ref()
                    .unwrap()
                    .record_ref
                    .clone();
                let vector = state
                    .slot(&who("c"))
                    .unwrap()
                    .selection
                    .as_ref()
                    .unwrap()
                    .composition_vector_ref
                    .clone()
                    .unwrap();
                let request = req(
                    "operator-accept",
                    revision,
                    now,
                    Control::HumanDecision(Box::new(HumanReview {
                        candidate: state.candidate.clone().unwrap(),
                        composition_vector_ref: vector,
                        supporting_verification_ref: support,
                        decision: HumanDecision::Accept,
                        evidence_refs: vec![],
                    })),
                );
                let operator = rf("explicit-scripted-human");
                let authority = self.approvals.freeze(
                    gate,
                    &request,
                    &state,
                    engine,
                    &batch,
                    &operator,
                    &mut self.used_approvals,
                    unit,
                )?;
                let grant = TrustedHumanDecision::provision(
                    &guard,
                    engine.caller(),
                    batch,
                    operator,
                    authority,
                )?;
                vec![t::OperatorCommand::Human(request, grant)]
            }
        };
        if (100..=123).contains(&self.fault) {
            operator_trials::alter(
                self.fault,
                &mut commands,
                &guard,
                engine,
                &self.batch.batch_ref,
            )?;
        }
        Ok(commands)
    }
    fn cancellation_scope(
        &mut self,
        now: u64,
        unit: &t::ControlUnit,
    ) -> crate::Result<(ExactRef, u64)> {
        unit.check()?;
        if self.fault == 150 {
            return Err(crate::Error("controlled_dispatcher_native_unknown"));
        }
        if self.fault == 9 {
            return Err(crate::Error("controlled_cleanup_scope_unavailable"));
        }
        if self.fault == 12 {
            fs::write(
                self.disk.root.join("state/team-controller-v1/unowned"),
                b"corrupt T inventory",
            )?;
        }
        Ok((rf("explicit-controlled-cancel-authority"), now + 124000))
    }
    fn claimed(&mut self, slot: usize, operation: PilotOperation) -> crate::Result<()> {
        if slot == 0 && operation == PilotOperation::Admit {
            fs::write(
                self.disk.root.join("normal-claimed-a-admit"),
                b"fresh T claim callback reached",
            )?;
            if self.fault == 2 {
                self.switch.set(true);
            }
            if self.fault == 3 {
                self.revoke.set(true);
            }
        }
        Ok(())
    }
}
struct ScriptAuthority {
    request: Request,
    identity: crate::coordination::native::SemanticIdentity,
    _generation: crate::coordination::native::SemanticGeneration,
    approval: crate::coordination::native::SemanticApproval,
}
impl SemanticAuthority for ScriptAuthority {
    fn authorize(&self, request: &Request) -> crate::Result<()> {
        require(
            request == &self.request,
            "explicit_operator_request_mismatch",
        )
    }
    fn controller_identity(&self) -> crate::Result<&crate::coordination::native::SemanticIdentity> {
        Ok(&self.identity)
    }
    fn controller_snapshot(
        &self,
        request: &Request,
    ) -> crate::Result<crate::coordination::native::SemanticSnapshot> {
        self.authorize(request)?;
        self.approval.snapshot(request)
    }
}
fn selection_for(
    source: &Sources,
    composition_vector_ref: Option<ExactRef>,
    candidate: Option<types::CandidateBinding>,
) -> Selection {
    let packet = source.resolved.packet();
    Selection {
        packet_ref: serde_json::from_value(source.resolved.manifest()["packet_ref"].clone())
            .unwrap(),
        source_manifest_ref: source.resolved.manifest_ref().clone(),
        context_ref: ExactRef {
            id: format!("context-{}", source.caller.assignment_id),
            sha256: packet["context_sha256"].as_str().unwrap().into(),
        },
        inputs_ref: ExactRef {
            id: format!("inputs-{}", source.caller.assignment_id),
            sha256: packet["inputs_sha256"].as_str().unwrap().into(),
        },
        composition_vector_ref,
        candidate,
    }
}
fn complete_runtime(name: &str, runtime: &mut Value) -> crate::Result<()> {
    let vectors: Value = serde_json::from_str(include_str!(
        "../../coordination/pilot-contract-v1-vectors.json"
    ))?;
    let request = &runtime["admit_request"];
    let mut receipt = vectors["chain"]["admit_receipt"].clone();
    receipt["caller"] = request["caller"].clone();
    receipt["request_id"] = request["request_id"].clone();
    receipt["request_sha256"] = json!(codec::structured_hash("admit", request)?);
    for key in ["reservation_ref", "context_sha256", "inputs_sha256"] {
        receipt["facts"][key] = request["payload"][key].clone();
    }
    for key in ["native_session_id", "native_task_id"] {
        receipt["facts"][key] = runtime["reserve_receipt"]["facts"][key].clone();
    }
    receipt["facts"]["execution_id"] = json!(format!("execution-{name}"));
    receipt["facts"]["policy_sha256"] = json!(codec::structured_hash(
        "policy",
        &request["payload"]["policy"]
    )?);
    let mut seal = vectors["chain"]["result_seal"].clone();
    seal["caller"] = request["caller"].clone();
    seal["admission_ref"] = crate::coordination::wire::receipt_ref(&receipt)?;
    seal["request_sha256"] = receipt["request_sha256"].clone();
    for key in [
        "reservation_ref",
        "native_session_id",
        "native_task_id",
        "execution_id",
        "policy_sha256",
        "context_sha256",
        "inputs_sha256",
    ] {
        seal[key] = receipt["facts"][key].clone();
    }
    let body = format!("actual controlled raw result {name}");
    seal["result"] = json!({"id":format!("result-{name}"),"bytes":body.len(),"sha256":codec::bytes_hash(body.as_bytes())});
    let mut observation = vectors["chain"]["lookup_completed"]["current"].clone();
    for key in [
        "caller",
        "reservation_ref",
        "admission_ref",
        "native_session_id",
        "native_task_id",
        "execution_id",
    ] {
        observation[key] = seal[key].clone();
    }
    observation["result_ref"] = crate::coordination::wire::seal_ref(&seal)?;
    observation["cancellation_ref"] = Value::Null;
    observation["observed_at_unix_ms"] = json!(10);
    runtime["admit_receipt"] = receipt;
    runtime["result_seal"] = seal;
    runtime["observation"] = observation;
    runtime["body"] = json!(body);
    validate_runtime_publication(runtime)
}

struct ActualLane {
    root: PathBuf,
    fault: u64,
    terminal_wait: bool,
    sender: Option<mpsc::SyncSender<ReportCommand>>,
    stop: Arc<AtomicBool>,
    thread: Option<t::OwnedReportThread>,
    execution: Option<Arc<AtomicBool>>,
    completed: mpsc::Receiver<()>,
    pending: usize,
    joined_scope: Option<t::ReportLaneClosed>,
}
enum ReportCommand {
    Start(u64, Instant, String, Arc<AtomicBool>),
    Material(t::Material, Instant),
}
impl ActualLane {
    fn new(
        root: PathBuf,
        outside: PathBuf,
        selected_domain: crate::coordination::native::authority_domain::DomainCapability,
    ) -> Self {
        let fault = read_owned(&root.join("normal-operator.json")).unwrap()["fault"]
            .as_u64()
            .unwrap_or(0);
        let owned_root = root.clone();
        let (sender, receiver) = mpsc::sync_channel::<ReportCommand>(16);
        let (complete, completed) = mpsc::sync_channel(16);
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = stop.clone();
        let thread = t::OwnedReportThread::spawn(move || {
            let mut reports = vec![];
            let mut anchor = None;
            let mut delivery = None;
            while !stopped.load(Ordering::Acquire) {
                let command = match receiver.recv_timeout(Duration::from_millis(10)) {
                    Ok(v) => v,
                    Err(mpsc::RecvTimeoutError::Timeout) => continue,
                    Err(_) => break,
                };
                let (event, deadline) = match command {
                    ReportCommand::Start(wall, origin, generation, execution) => {
                        assert!(
                            anchor
                                .replace((wall, origin, generation, execution))
                                .is_none()
                        );
                        continue;
                    }
                    ReportCommand::Material(event, deadline) => (event, deadline),
                };
                if stopped.load(Ordering::Acquire) {
                    reports.push(
                        json!({"event":format!("{event:?}"),"error":"native_reporting_cancelled"}),
                    );
                    let _ = complete.try_send(());
                    break;
                }
                let (wall, origin, generation, execution) = anchor.as_ref().unwrap();
                let reporting_started = t::measurement::now();
                let budget = crate::coordination::native::EffectBudget::new(
                    deadline.min(Instant::now() + Duration::from_secs(3)),
                    execution.clone(),
                );
                let result = budget.and_then(|budget| {
                    budget.check()?;
                    let (selected, engine) =
                        Selected::restore(&root, selected_domain.fork()?, Some(&budget))?;
                    let guard = budget.guard(&root)?;
                    let query = encode(&ProgressQuery {
                        contract: CONTRACT.into(),
                        authority_id: "authority".into(),
                        batch_ref: selected.batch.batch_ref.clone(),
                        now_unix_ms: *wall + origin.elapsed().as_millis() as u64,
                        max_age_ms: 240000,
                    })?;
                    let (report, current) = crate::handoff_reporting::native::derive_snapshot(
                        &root,
                        &query,
                        engine.caller(),
                        &guard,
                    )?;
                    let end =
                        *wall + deadline.saturating_duration_since(*origin).as_millis() as u64;
                    require(
                        current.valid_at(end),
                        "controlled_reporting_horizon_unsupported",
                    )?;
                    drop(guard);
                    budget.check()?;
                    if delivery.is_none() {
                        delivery = Some(
                            crate::handoff_reporting::native::ControllerReporting::controlled_lane(
                                &root,
                                &outside,
                                engine.caller().workspace.clone(),
                                &report,
                                (*wall, *origin, generation.clone()),
                                execution.clone(),
                                deadline,
                            )?,
                        );
                    }
                    delivery
                        .as_mut()
                        .unwrap()
                        .deliver(engine.caller(), query, report, deadline)
                });
                if t::measurement::enabled() {
                    let status = match &result {
                        Err(e) => t::measurement::classify(e.code()),
                        Ok(report) if report["error"] == "storage_limit" => {
                            t::measurement::Status::StorageLimit
                        }
                        Ok(report) if report["delivery"] == "received" => {
                            t::measurement::Status::Received
                        }
                        Ok(report) if report["delivery"] == "same-basis-no-retry" => {
                            t::measurement::Status::Suppressed
                        }
                        Ok(_) => t::measurement::Status::Refused,
                    };
                    t::measurement::record(
                        t::measurement::Metric::Reporting,
                        event as u16,
                        reporting_started,
                        status,
                    );
                }
                reports.push(match result {
                    Ok(mut report) => {
                        report["event"] = json!(format!("{event:?}"));
                        report
                    }
                    Err(error) => json!({"event":format!("{event:?}"),"error":error.code()}),
                });
                let _ = complete.try_send(());
            }
            for command in receiver.try_iter().take(16) {
                if let ReportCommand::Material(event, _) = command {
                    reports.push(
                        json!({"event":format!("{event:?}"),"error":"native_reporting_cancelled"}),
                    );
                    let _ = complete.try_send(());
                }
            }
            // Drop the actual selected peer/store in this owning thread before
            // acknowledging that the lane has joined.
            drop(delivery);
            write_owned(&root.join("normal-material.json"), &json!(reports));
        });
        Self {
            root: owned_root,
            fault,
            terminal_wait: false,
            sender: Some(sender),
            stop,
            thread: Some(thread),
            execution: None,
            completed,
            pending: 0,
            joined_scope: None,
        }
    }
}
impl t::OwnedReportLane for ActualLane {
    fn request_stop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(stop) = &self.execution {
            stop.store(true, Ordering::Release);
        }
        self.sender.take();
    }
    fn poll_joined(&mut self) -> bool {
        if self.thread.as_ref().is_some_and(|t| t.is_finished()) {
            let thread = self.thread.take().unwrap();
            self.joined_scope = thread.join().unwrap();
        }
        self.thread.is_none()
    }
}
impl t::NormalReporter for ActualLane {
    fn bind_owned_scope(&mut self, scope: t::ReportLaneScope) -> crate::Result<()> {
        require(
            self.execution.is_none(),
            "dispatcher_reporter_already_started",
        )?;
        self.thread
            .as_mut()
            .ok_or(crate::Error("dispatcher_reporter_not_owned"))?
            .bind(scope)
    }
    fn close_joined_scope(&mut self) -> crate::Result<t::ReportLaneClosed> {
        self.joined_scope
            .take()
            .ok_or(crate::Error("dispatcher_reporter_not_joined"))
    }
    fn start(
        &mut self,
        wall: u64,
        origin: Instant,
        generation: String,
        execution: Arc<AtomicBool>,
    ) -> crate::Result<()> {
        self.execution = Some(execution.clone());
        require(
            self.thread
                .as_ref()
                .is_some_and(|thread| thread.matches_generation(&generation)),
            "dispatcher_reporter_generation",
        )?;
        self.sender
            .as_ref()
            .ok_or(crate::Error("team_report_stopped"))?
            .try_send(ReportCommand::Start(wall, origin, generation, execution))
            .map_err(|_| crate::Error("team_report_capacity"))
    }
    fn material(&mut self, event: t::Material, deadline: Instant) -> crate::Result<()> {
        if event == t::Material::Terminal && matches!(self.fault, 14 | 15) {
            let confirmed = read_owned(&self.root.join("normal-confirmed-completion.json"))?;
            require(
                confirmed["phase"] == "completed",
                "controlled_completion_not_reached",
            )?;
            fs::write(
                self.root.join("normal-terminal-boundary"),
                b"confirmed completion before fallible terminal reporting",
            )?;
            if self.fault == 14 {
                return Err(crate::Error("controlled_terminal_report_failed"));
            }
            self.terminal_wait = true;
        }
        require(
            event == t::Material::Unknown
                || !self
                    .execution
                    .as_ref()
                    .is_some_and(|s| s.load(Ordering::Acquire)),
            "team_controller_stopped",
        )?;
        self.sender
            .as_ref()
            .ok_or(crate::Error("team_report_stopped"))?
            .try_send(ReportCommand::Material(event, deadline))
            .map_err(|_| crate::Error("team_report_capacity"))?;
        self.pending += 1;
        Ok(())
    }
    fn flushed(&mut self) -> crate::Result<bool> {
        require(
            !self
                .execution
                .as_ref()
                .is_some_and(|s| s.load(Ordering::Acquire)),
            "team_controller_stopped",
        )?;
        while self.completed.try_recv().is_ok() {
            self.pending -= 1;
        }
        Ok(self.pending == 0 && !self.terminal_wait)
    }
}
impl Drop for ActualLane {
    fn drop(&mut self) {
        t::OwnedReportLane::request_stop(self);
        if let Some(thread) = self.thread.take() {
            thread.join().unwrap();
        }
    }
}

#[test]
fn deferred_selected_reader_cells_deny_until_install_and_remain_shared_with_publisher() {
    // Metadata-only fixture: no compiler subprocess, Run, native invocation or
    // environment mutation is needed to exercise the real deferred install.
    let fixture = Flow::new();
    let root = fixture.d.f.dir.path();
    let builds = ["a", "b", "c", "d"]
        .map(|name| (name, rf("djinn")))
        .into_iter()
        .collect::<BTreeMap<_, _>>();
    write_owned(&root.join("normal-builds.json"), &json!(builds));
    write_owned(
        &root.join("normal-operator.json"),
        &json!({"commands":[],"fault":0}),
    );
    approvals::Record::enroll(root, &fixture.d.disk.catalog().unwrap()).unwrap();
    let (mut selected, mut engine) = Selected::restore_deferred(
        root,
        fixture.d.f.selected_domain.member().unwrap(),
        None,
        true,
    )
    .unwrap();
    let original = selected.readers.clone();
    let mut publisher = Publisher::selected(&selected);
    let unit = t::ControlUnit::metadata().unwrap();
    let budget = EffectBudget::new(unit.deadline(), unit.stop().flag()).unwrap();
    let header = ImportHeader {
        contract: CONTRACT.into(),
        authority_id: "authority".into(),
        request_id: "deferred-reader-smoke".into(),
        expected_revision: 0,
        at_unix_ms: 10,
        caller: selected.batch.pins[2].role.caller.clone(),
        assignment_revision: 1,
        source_manifest_ref: None,
        profile_ref: selected.batch.pins[2].profile_ref.clone(),
    };
    assert_eq!(original.len(), 4);
    assert!(selected.selection_owner.is_none());
    assert!(selected.historical.is_empty());
    assert!(Rc::ptr_eq(&selected.reads, &publisher.reads));
    for (index, cell) in original.iter().enumerate() {
        assert!(cell.controlled_is_unenrolled());
        assert!(cell.controlled_check_budget(&budget).is_err());
        assert!(Arc::ptr_eq(cell, &publisher.readers[index]));
        assert!(
            engine
                .caller()
                .host
                .profile(&selected.batch.pins[index].profile_ref)
                .is_err()
        );
        assert!(
            engine
                .caller()
                .host
                .admission_consent(&selected.batch.pins[index].role.caller, 1)
                .is_err()
        );
    }
    assert_eq!(
        t::CoordinationPort::select_native_read(&mut publisher, &engine, &header, &budget)
            .unwrap_err()
            .reason,
        Reason::ProfileUnqualified
    );
    assert!(
        publisher
            .reads
            .profiles
            .iter()
            .all(|entry| entry.get().is_none())
    );
    selected
        .install(
            &mut engine,
            None,
            unit.deadline(),
            false,
            Some(&unit),
            false,
        )
        .unwrap();
    for (index, name) in ["a", "b", "c", "d"].iter().enumerate() {
        assert!(Arc::ptr_eq(&original[index], &selected.readers[index]));
        assert!(Arc::ptr_eq(&original[index], &publisher.readers[index]));
        original[index].controlled_check_budget(&budget).unwrap();
        assert!(
            engine
                .caller()
                .host
                .profile(&selected.batch.pins[index].profile_ref)
                .is_ok()
        );
        let input = t::NormalInputs::effect(
            &mut selected,
            index,
            PilotOperation::Reserve,
            &mut engine,
            10,
            &unit,
        )
        .unwrap();
        assert!(Arc::ptr_eq(&input.reader, &original[index]));
        let runtime = read_owned(&root.join(format!("runtime-{name}.json"))).unwrap();
        let mut selected_header = header.clone();
        selected_header.caller = selected.batch.pins[index].role.caller.clone();
        selected_header.profile_ref = input.profile.clone();
        selected_header.source_manifest_ref =
            serde_json::from_value(runtime["source_manifest_ref"].clone()).unwrap();
        t::CoordinationPort::select_native_read(&mut publisher, &engine, &selected_header, &budget)
            .unwrap();
        assert!(
            publisher.reads.profiles[publisher.reads.active[index].get()]
                .get()
                .is_some()
        );
    }
    publisher.readers.pop();
    assert_eq!(
        t::CoordinationPort::select_native_read(&mut publisher, &engine, &header, &budget)
            .unwrap_err()
            .reason,
        Reason::BindingMismatch
    );
    publisher.readers = selected.readers.clone();
    publisher.readers[2] = publisher.readers[1].clone();
    assert_eq!(
        t::CoordinationPort::select_native_read(&mut publisher, &engine, &header, &budget)
            .unwrap_err()
            .reason,
        Reason::BindingMismatch
    );
    unit.stop().close();
    assert!(
        original
            .iter()
            .all(|cell| cell.controlled_check_budget(&budget).is_err())
    );
    assert_eq!(
        fixture.revision(),
        0,
        "reader allocation/install must not create K work"
    );
}

#[test]
fn owned_native_child_entry() {
    if std::env::var_os("COVEN_T_CONTROLLED_CHILD").as_deref() != Some(std::ffi::OsStr::new("1")) {
        return;
    }
    t::protect_resource_fds().unwrap(); // Before readers, reporting, or any worker spawn.
    let _load_session = t::measurement::session();
    let root = PathBuf::from(std::env::var_os("COVEN_T_CONTROLLED_ROOT").unwrap());
    let inventory = PathBuf::from(std::env::var_os("COVEN_T_CONTROLLED_INVENTORY").unwrap());
    let restore_unit = t::ControlUnit::metadata().unwrap();
    let capture = std::env::var_os("COVEN_T_FINALIZATION_FD")
        .is_some()
        .then(|| {
            crate::read_fs::observed::Capture::begin(
                restore_unit.deadline(),
                restore_unit.stop().flag(),
            )
            .unwrap()
        });
    if capture.is_some() {
        t::OriginalQueuedEnrollment::observe_original_inputs(&root, &inventory, &restore_unit)
            .unwrap();
    }
    let plan: t::Plan =
        serde_json::from_value(read_owned(&root.join("selected-normal-plan.json")).unwrap())
            .unwrap();
    let pending = t::receive_selected_domain(
        &root,
        plan.workspace_binding.clone(),
        &plan.coordination_authority_id,
        &restore_unit,
    )
    .unwrap();
    let queued_reads = capture.map(|capture| capture.finish().unwrap());
    let deferred = Rc::new(DeferredLinkedHistory::default());
    let catalog = read_owned(&root.join("owned-inventory-evidence/catalog.json")).unwrap();
    let config = (catalog["batches"].as_array().unwrap().len() == 2)
        .then(|| normal_rework_config(&root, &plan, deferred.clone()).unwrap());
    let factory_config = config.clone();
    let (_bootstrap_owner,selected,engine,publisher,_reporting,result,handoff_frames_before) =
        t::controlled_native_entry(&root,&inventory,plan,config.as_ref(),pending,restore_unit,
        |journal,plan,context,ipc,seal| {
            // No K issuer, caller, profile, or report worker exists before this
            // original Owner/latch-authenticated seal reaches the factory.
            let budget = seal.budget()?;
            let owner = crate::coordination::native::authority_domain::TrustedBootstrapSelection::adopt_authenticated(seal)?;
            let (mut selected,mut engine) = Selected::restore_deferred(&root,owner.member()?,Some(&budget),true)?;
            selected.queued_reads = queued_reads;
            if let Some(config) = factory_config {
                *deferred.0.borrow_mut() = Some(Rc::new(LinkedHistory { selected_domain:selected.selected_domain.fork()?,disk:selected.disk.clone(),scope:config.request.scope.clone(),diagnostic_calls:Cell::new(0),diagnostic_extra:Cell::new(0) }));
                selected.rework = Some(config);
            }
            let mut publisher = Publisher::selected(&selected);
            let mut reporting = ActualLane::new(root.clone(),inventory.parent().unwrap().into(),selected.selected_domain.fork()?);
            let before = (126..=132).contains(&selected.fault).then(||store::load(engine.caller()).unwrap().frames);
            budget.check()?;
            let result = t::controlled_native_program(journal,plan,context,ipc,&mut engine,&mut publisher,&mut selected,&mut reporting);
            Ok((owner,selected,engine,publisher,reporting,result,before))
        }).unwrap();
    let handoff_fds_closed = (126..=132).contains(&selected.fault).then(|| {
        [190, 191].iter().all(|fd| {
            let flags = unsafe { libc::fcntl(*fd, libc::F_GETFD) };
            flags < 0 && std::io::Error::last_os_error().raw_os_error() == Some(libc::EBADF)
        })
    });
    let state = selected.state(&engine);
    let history = store::load(engine.caller()).unwrap();
    let accepted = state
        .candidate
        .as_ref()
        .is_some_and(|candidate| service::accepted(&state, candidate, history.time));
    let material = read_owned(&root.join("normal-material.json")).ok();
    let material_summary=material.as_ref().and_then(Value::as_array).map(|events|events.iter().map(|event|json!({
        "event":event["event"],"delivery":event["delivery"],"error":event["error"],"rows":event["rows"],"receives":event["receives"],"verification_refs":event["verification_refs"],"human_refs":event["human_refs"],"before":event["before"],"after":event["after"]
    })).collect::<Vec<_>>());
    let directory_fds_cloexec = engine
        .caller()
        .journal_directory
        .as_ref()
        .is_some_and(|cap| {
            use std::os::fd::AsRawFd;
            let (parent, journal, _) = cap.transfer();
            [parent, journal].iter().all(|file| {
                let flags = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_GETFD) };
                flags >= 0 && flags & libc::FD_CLOEXEC != 0
            })
        });
    write_owned(
        &root.join("normal-result.json"),
        &json!({"error":result.err().map(|e|e.code()),"contributions":state.contributions.len(),"candidate":state.candidate.is_some(),"decisions":state.decisions.len(),"accepted":accepted,
            "directory_enrolled":engine.caller().journal_directory.is_some(),"directory_fds_cloexec":directory_fds_cloexec,"directory_exec_probe":root.join("directory-exec-probe").exists(),
            "measurement_child_gate_close_us":t::measurement::first_point(t::measurement::Metric::GateClose),"measurement_resource_joined":t::measurement::last_status(t::measurement::Metric::ResourceJoin)==Some(t::measurement::Status::Ok),
            "directory_handoff":read_owned(&root.join("directory-handoff-probe.json")).ok(),"directory_handoff_frames_before":handoff_frames_before,"directory_handoff_frames_after":if handoff_frames_before.is_some() {Some(history.frames)} else {None},"directory_handoff_fds_closed":handoff_fds_closed,
            "k_consumptions":state.contributions.iter().map(|c|json!({"caller":c.caller,"reference":c.consumption_ref})).collect::<Vec<_>>(),
            "k_decisions":state.decisions.iter().map(|(r,d,_)|json!({"reference":r,"operation":d.operation})).collect::<Vec<_>>(),
            "k_evidence":history.entries.values().filter(|e| e.confirmed && e.stage.request.as_ref().is_some_and(|r|matches!(r.control,Control::ImportNative(_)))).filter_map(|e| e.stage.receipt.as_ref().and_then(|r|r.record_ref.clone())).collect::<Vec<_>>(),
            "overlap":root.join("normal-overlap").exists(),"first_result_while_sibling_held":root.join("normal-first-result").exists(),
             "admit_invocations":(["a","b","c","d"].map(|name|fs::metadata(root.join(format!("normal-invoke-{name}-admit"))).map_or(0,|m|m.len()))),
              "reserve_invocations":(["a","b","c","d"].map(|name|fs::metadata(root.join(format!("normal-invoke-{name}-reserve"))).map_or(0,|m|m.len()))),
              "cancel_invocations":(["a","b","c","d"].map(|name|fs::metadata(root.join(format!("normal-invoke-{name}-cancel"))).map_or(0,|m|m.len()))),
             "original_verifier_no_execution":state.slot(&who("d")).ok().is_some_and(|s|s.proven_no_execution()),
             "original_verifier_admission":state.slot(&who("d")).ok().is_some_and(|s|s.facts.admission.is_some()),
             "boundaries":read_owned(&root.join("normal-boundaries.json")).unwrap_or(json!([])),
            "claimed_callback":root.join("normal-claimed-a-admit").exists(),
            "materials":material_summary,
            "slots":state.slots.values().map(|s| json!({"revision":s.revision,"reserved":s.facts.reservation.is_some(),"admitted":s.facts.admission.is_some(),"terminal":s.terminal()})).collect::<Vec<_>>(),
            "cleanup":read_owned(&root.join("normal-cleanup.json")).ok(),"semantic_trace":publisher.semantic_trace,"semantic_entries":publisher.semantic_entries}),
    );
}

fn prepare_normal_case(approved: bool, fault: u64) -> (Flow, PathBuf, t::Plan) {
    let mut f = Flow::new();
    let root = f.d.f.dir.path().to_path_buf();
    let source = root.join("controlled-producer.c");
    fs::write(&source, t::CONTROLLED_PRODUCER_SOURCE).unwrap();
    assert!(
        std::process::Command::new("/usr/bin/cc")
            .args(["-O1", "-o"])
            .arg(root.join("djinn-a"))
            .arg(source)
            .status()
            .unwrap()
            .success()
    );
    for name in ["b", "c", "d"] {
        fs::copy(root.join("djinn-a"), root.join(format!("djinn-{name}"))).unwrap();
    }
    let build = ExactRef {
        id: "controlled-build".into(),
        sha256: codec::bytes_hash(&fs::read(root.join("djinn-a")).unwrap()),
    };
    for (index, name) in ["a", "b", "c", "d"].iter().enumerate() {
        f.selected_worker_builds
            .insert((*name).into(), build.clone());
        f.d.f.pins[index].profile_ref = serde_json::from_value(
            runtime_profile_with_reader(
                &root,
                f.d.f.engine.caller().workspace.clone(),
                name,
                controlled_producer(),
                Some(build.clone()),
                |r| r,
            )
            .profile_ref()
            .clone(),
        )
        .unwrap();
    }
    let mut catalog = f.d.disk.catalog().unwrap();
    catalog["batches"][0]["pins"]=json!(f.d.f.pins.iter().map(|p|json!({"owner_ref":p.owner_ref,"ticket_revision":p.ticket_revision,"scope_ref":p.scope_ref,"profile_ref":p.profile_ref})).collect::<Vec<_>>());
    write_owned(&f.d.disk.directory.join("catalog.json"), &catalog);
    let mut evidence = f.d.disk.evidence().unwrap();
    evidence["catalog_sha256"] = json!(codec::bytes_hash(&encode(&catalog).unwrap()));
    f.d.disk.save(&evidence);
    write_owned(
        &root.join("normal-builds.json"),
        &json!(f.selected_worker_builds),
    );
    write_owned(
        &root.join("normal-operator.json"),
        &json!({"commands":if approved {vec!["input-review:consume:a","input-review:consume:b","independent-review:pass","human-decision:accept"]} else {vec![]},"fault":fault}),
    );
    if fault == 1 {
        fs::write(
            root.join("normal-lost-ack-a"),
            b"explicit controlled producer ACK loss",
        )
        .unwrap();
    }
    if fault == 5 || (9..=12).contains(&fault) {
        fs::write(
            root.join("normal-stop-on-overlap"),
            b"explicit owned IPC stop after both contributors are live",
        )
        .unwrap();
    }
    let mut plan = t::Plan {
        authority_id: "controller".into(),
        run_id: "run".into(),
        workspace_binding: f.d.f.engine.caller().workspace.clone(),
        coordination_authority_id: "authority".into(),
        owner_ref: f.d.f.pins[0].owner_ref.clone(),
        batch_ref: f.d.f.batch.batch_ref.clone(),
        authorized_batch_vector_ref: f.d.f.batch.batch.authorized_batch_vector_ref.clone(),
        selection_authority_ref: rf("explicit-controlled-selection"),
        profile_ref: rf("controlled-profile-selection"),
        report_selection_ref: rf("controlled-report-selection"),
        roles: f
            .d
            .f
            .pins
            .iter()
            .enumerate()
            .map(|(index, p)| {
                let name = ["a", "b", "c", "d"][index];
                let profile = runtime_profile_with_reader(
                    &root,
                    f.d.f.engine.caller().workspace.clone(),
                    name,
                    controlled_producer(),
                    Some(build.clone()),
                    |r| r,
                );
                t::Role {
                    caller: p.role.caller.clone(),
                    purpose: match name {
                        "c" => t::Purpose::Compose,
                        "d" => t::Purpose::Verify,
                        _ => t::Purpose::Contribute,
                    },
                    ticket_ref: p.role.task_ref.clone(),
                    ticket_revision: p.ticket_revision,
                    scope_ref: p.scope_ref.clone(),
                    task_ref: p.role.task_ref.clone(),
                    source_basis_ref: p.role.source_constraints_ref.clone(),
                    store_binding_ref: profile.data().store_binding_ref.clone(),
                    provider: t::Provider {
                        provider_id: "fixture".into(),
                        model_id: "fixture-model".into(),
                        credential_ref: None,
                    },
                    execution_authority_ref: rf("explicit-controlled-execution"),
                    keys: t::RoleKeys {
                        reserve: format!("reserve-{name}"),
                        admit: format!("admit-{name}"),
                        cancel: format!("cancel-{name}"),
                    },
                }
            })
            .collect(),
        limits: t::Limits {
            batch_ms: 240000,
            control_call_ms: 3000,
            admit_wait_ms: 75000,
            stop_wait_ms: 5000,
            start_wait_ms: 3000,
            max_parallel_contributors: 2,
            max_admissions: 4,
        },
    };
    if fault == 4 {
        plan.limits.batch_ms = 205000;
    }
    if fault == 13 {
        // Fresh TEST INPUT before Plan hashing/enrollment: isolate cleanup's
        // 121s floor, not a one-second bootstrap race or renewal of a live Owner.
        plan.limits.batch_ms = 4000;
        assert_eq!(plan.limits.start_wait_ms, 3000);
        assert_eq!(plan.limits.control_call_ms, 3000);
        let batch = Duration::from_millis(plan.limits.batch_ms);
        assert!(Duration::from_millis(plan.limits.start_wait_ms) < batch);
        assert!(batch < t::controlled_cleanup_bound());
    }
    match fault {
        6 => plan.roles[0].provider.provider_id = "different-provider".into(),
        7 => plan.roles[0].provider.model_id = "different-model".into(),
        8 => plan.roles[0].provider.credential_ref = Some(rf("different-credential")),
        _ => {}
    }
    (f, root, plan)
}
fn prepare_normal_rework(f: &Flow, root: &Path, plan: &t::Plan) -> t::NormalSelection {
    let old = selected_batches(&f.d.disk.catalog().unwrap()).remove(0);
    let mut pins = old.pins.clone();
    pins[3].role.caller.attempt_id = "d-2".into();
    let mut vector = old.vector.clone();
    vector.roles = pins.iter().map(|p| p.role.clone()).collect();
    let mut batch = old.batch.clone();
    batch.authorized_batch_vector_ref = ExactRef {
        id: "rework-vector".into(),
        sha256: c_hash(c::ReportingDomain::AuthorizedVector, &vector).unwrap(),
    };
    let reference = ExactRef {
        id: "rework-batch".into(),
        sha256: c_hash(c::ReportingDomain::Batch, &batch).unwrap(),
    };
    let new = SelectedBatchAuthority::provision(batch, vector, reference, pins, &Approval).unwrap();
    let mut catalog = f.d.disk.catalog().unwrap();
    catalog["batches"].as_array_mut().unwrap().push(json!({"batch":new.batch,"vector":new.vector,"batch_ref":new.batch_ref,
            "pins":new.pins.iter().map(|p|json!({"owner_ref":p.owner_ref,"ticket_revision":p.ticket_revision,"scope_ref":p.scope_ref,"profile_ref":p.profile_ref})).collect::<Vec<_>>()}));
    write_owned(&f.d.disk.directory.join("catalog.json"), &catalog);
    let mut evidence = f.d.disk.evidence().unwrap();
    evidence["catalog_sha256"] = json!(codec::bytes_hash(&encode(&catalog).unwrap()));
    f.d.disk.save(&evidence);
    let path = root.join("runtime-d.json");
    let mut replacement = read_owned(&path).unwrap();
    replacement["reserve_request"]["caller"] = json!(new.pins[3].role.caller);
    replacement["reserve_request"]["request_id"] = json!("reserve-d-rework");
    replacement["reserve_receipt"]["caller"] = json!(new.pins[3].role.caller);
    replacement["reserve_receipt"]["request_id"] = json!("reserve-d-rework");
    replacement["reserve_receipt"]["request_sha256"] =
        json!(codec::structured_hash("reserve", &replacement["reserve_request"]).unwrap());
    replacement["observation"]["caller"] = json!(new.pins[3].role.caller);
    replacement["observation"]["reservation_ref"] =
        crate::coordination::wire::receipt_ref(&replacement["reserve_receipt"]).unwrap();
    write_owned(&root.join("normal-replacement-runtime.json"), &replacement);
    let mut rejected = read_owned(&path).unwrap();
    rejected["reserve_receipt"] = json!({"contract":codec::CONTRACT,"operation":"reserve","caller":old.pins[3].role.caller,"request_id":"reserve-d",
            "request_sha256":codec::structured_hash("reserve",&rejected["reserve_request"]).unwrap(),"authority_revision":1,"outcome":"rejected","reason":"controlled capacity refusal",
            "facts":{"execution_authorized":false,"execution_id":null,"reservation_ref":null}});
    rejected["observation"] = Value::Null;
    write_owned(&path, &rejected);
    approvals::Record::enroll(root, &f.d.disk.catalog().unwrap()).unwrap();
    normal_rework_selection(root, plan, &f.d.f.selected_domain.member().unwrap()).unwrap()
}
fn normal_case(approved: bool, fault: u64) -> Value {
    let (f, root, plan) = prepare_normal_case(approved, fault);
    let mut result = if fault >= 20 {
        let selection = prepare_normal_rework(&f, &root, &plan);
        match qualified_directory(&f.d.f.engine) {
            Some(cap) => t::exercise_owned_normal_selected_enrolled(
                &root,
                plan,
                Some(selection),
                Some(cap),
                f.d.f.selected_domain.member().unwrap(),
            ),
            None => t::exercise_owned_normal_selected(
                &root,
                plan,
                Some(selection),
                f.d.f.selected_domain.member().unwrap(),
            ),
        }
    } else {
        approvals::Record::enroll(&root, &f.d.disk.catalog().unwrap()).unwrap();
        match qualified_directory(&f.d.f.engine) {
            Some(cap) if t::measurement::enabled() => {
                match t::exercise_owned_normal_measured(
                    &root,
                    plan,
                    Some(cap),
                    f.d.f.selected_domain.member().unwrap(),
                ) {
                    Ok(result) => result,
                    Err(e) => json!({"error":e.code(),"stage":"provision"}),
                }
            }
            Some(cap) => t::exercise_owned_normal_selected_enrolled(
                &root,
                plan,
                None,
                Some(cap),
                f.d.f.selected_domain.member().unwrap(),
            ),
            None => t::exercise_owned_normal(&root, plan, f.d.f.selected_domain.member().unwrap()),
        }
    };
    if fault == 13 {
        result["parent_observed_active"] =
            json!(root.join("normal-parent-observed-active").exists());
    }
    result
}
#[test]
fn completion_boundary_terminal_report_failure_preserves_confirmed_normal_completion() {
    let result = normal_case(true, 14);
    assert_eq!(
        result["terminal_boundary"], true,
        "must witness completion, not a generic earlier error: {result}"
    );
    assert_eq!(
        result["error"], "controlled_terminal_report_failed",
        "{result}"
    );
    assert_completion_preserved(&result);
}
#[test]
fn actual_owned_two_consumes_get_distinct_units_only_after_current_committed_postchecks() {
    let result = normal_case(true, 16);
    assert_eq!(result["error"], Value::Null, "{result}");
    assert_eq!(result["accepted"], true, "{result}");
    let trace = result["semantic_trace"].as_array().unwrap();
    let contributions: Vec<_> = trace
        .iter()
        .filter(|r| r["key"].as_str().unwrap().starts_with("operator-consume-"))
        .collect();
    assert_eq!(contributions.len(), 2);
    assert_eq!(contributions[0]["key"], "operator-consume-a");
    assert_eq!(contributions[1]["key"], "operator-consume-b");
    assert_eq!(contributions[0]["post_ok"], true);
    assert_eq!(contributions[1]["post_ok"], true);
    for row in &contributions {
        assert_eq!(row["floor_reached"], true, "{result}");
        assert!(
            row["finished_ms"].as_u64().unwrap() - row["started_ms"].as_u64().unwrap() >= 1800,
            "{result}"
        );
    }
    assert!(
        contributions[0]["finished_ms"].as_u64().unwrap()
            <= contributions[0]["deadline_ms"].as_u64().unwrap()
    );
    assert!(
        contributions[1]["finished_ms"].as_u64().unwrap()
            <= contributions[1]["deadline_ms"].as_u64().unwrap()
    );
    assert!(
        contributions[1]["deadline_ms"].as_u64().unwrap()
            > contributions[0]["deadline_ms"].as_u64().unwrap()
    );
    assert!(
        contributions[1]["finished_ms"].as_u64().unwrap()
            - contributions[0]["started_ms"].as_u64().unwrap()
            > 3000,
        "the two actual requests must exceed one aggregate unit"
    );
    assert_eq!(
        contributions[1]["cas"].as_u64().unwrap(),
        contributions[0]["cas"].as_u64().unwrap() + 2
    );
    assert_eq!(contributions[0]["at"], contributions[1]["at"]);
    assert_eq!(result["admissions_spent"], 4);
    assert_eq!(result["admit_invocations"], json!([1, 1, 1, 1]));
}
#[test]
fn completion_boundary_ipc_stop_during_terminal_flush_preserves_confirmed_normal_completion() {
    let result = normal_case(true, 15);
    assert_eq!(
        result["terminal_boundary"], true,
        "must witness completion: {result}"
    );
    assert_eq!(result["parent_stop_sent"], true, "{result}");
    assert_eq!(
        result["stop_publication"], true,
        "the completed Host stop uses the confirmed journal revision: {result}"
    );
    assert_eq!(result["error"], "team_controller_stopped", "{result}");
    assert_completion_preserved(&result);
}
fn assert_completion_preserved(result: &Value) {
    assert_eq!(result["completion_snapshot_preserved"], true, "{result}");
    assert_eq!(result["completion_defenses"], true, "{result}");
    assert_eq!(result["checkpoint"]["phase"], "completed");
    assert_eq!(result["status"]["effective_phase"], "completed");
    assert_eq!(result["status"]["owner"], "lost");
    assert_eq!(result["cleanup"]["ledger_calls"], 0);
    assert_eq!(result["cleanup"]["completed"], true);
    assert_eq!(result["cleanup"]["joined"], true);
    assert_eq!(result["cancel_invocations"], json!([0, 0, 0, 0]));
    assert_eq!(result["admit_invocations"], json!([1, 1, 1, 1]));
    assert_eq!(result["decisions"], 2);
    assert_eq!(result["accepted"], true);
    eprintln!(
        "ARC0038_COMPLETION_BOUNDARY {}",
        json!({"error":result["error"],"phase":result["checkpoint"]["phase"],"preserved":result["completion_snapshot_preserved"],"defenses":result["completion_defenses"],"cleanup":result["cleanup"],"stop_publication":result["stop_publication"],"stop_publication_error":result["stop_publication_error"]})
    );
}
#[test]
fn active_cleanup_boundary_original_short_horizon_refuses_before_native_scope_and_joins() {
    assert_eq!(t::controlled_cleanup_bound(), Duration::from_secs(121));
    let result = normal_case(true, 13);
    assert_eq!(
        result["parent_observed_active"], true,
        "must reach the actual original owned active-child witness: {result}"
    );
    assert_eq!(
        result["cleanup"]["setup_error"], "team_controller_cleanup_budget",
        "must witness the automatic cleanup refusal: {result}"
    );
    assert_eq!(result["cleanup"]["joined"], true);
    assert_eq!(result["cleanup"]["unknown"], true);
    assert_eq!(result["cleanup"]["ledger_calls"], 0);
    assert_eq!(result["reserve_invocations"], json!([0, 0, 0, 0]));
    assert_eq!(result["cancel_invocations"], json!([0, 0, 0, 0]));
    assert_eq!(result["admissions_spent"], 0);
    assert_eq!(result["admit_invocations"], json!([0, 0, 0, 0]));
    assert_eq!(result["checkpoint"]["started_at_unix_ms"], 10);
    assert_eq!(result["checkpoint"]["deadline_unix_ms"], 4010);
    let original_batch = Duration::from_millis(
        result["checkpoint"]["deadline_unix_ms"].as_u64().unwrap()
            - result["checkpoint"]["started_at_unix_ms"].as_u64().unwrap(),
    );
    assert_eq!(original_batch, Duration::from_secs(4));
    assert!(Duration::from_secs(3) < original_batch);
    assert!(original_batch < t::controlled_cleanup_bound());
    assert_eq!(result["status"]["effective_phase"], "unknown");
    eprintln!(
        "ARC0038_ACTIVE_CLEANUP_BOUNDARY {}",
        json!({"deadline":result["checkpoint"]["deadline_unix_ms"],"cleanup":result["cleanup"],"phase":result["status"]["effective_phase"]})
    );
}
#[test]
fn actual_normal_owned_connected_operator_rework_preserves_original_child_and_four_admissions() {
    let result = normal_case(true, 20);
    eprintln!(
        "ARC0038_CONNECTED_REWORK {}",
        json!({"error":result["error"],"operator_sent":result["operator_sent"],
        "admissions_spent":result["admissions_spent"],"admit_invocations":result["admit_invocations"],"reserve_invocations":result["reserve_invocations"],
        "original_plan":result["original_handle"]["plan_ref"],"current_plan":result["checkpoint"]["plan_ref"],"pending":result["pending"],
        "phase":result["checkpoint"]["phase"],"cleanup":result["cleanup"]})
    );
    assert_eq!(result["error"], Value::Null, "{result}");
    assert_eq!(result["operator_sent"], true, "{result}");
    assert_eq!(result["siblings_preserved"], true, "{result}");
    assert_eq!(result["owner_preserved"], true, "{result}");
    assert_eq!(result["admissions_spent"], 4, "{result}");
    assert_eq!(result["admit_invocations"], json!([1, 1, 1, 1]), "{result}");
    assert_eq!(
        result["reserve_invocations"],
        json!([1, 1, 1, 2]),
        "{result}"
    );
    assert_eq!(result["original_verifier_no_execution"], true, "{result}");
    assert_eq!(result["original_verifier_admission"], false, "{result}");
    assert_ne!(
        result["checkpoint"]["plan_ref"], result["original_handle"]["plan_ref"],
        "{result}"
    );
    assert_eq!(result["checkpoint"]["deadline_unix_ms"], 240010, "{result}");
    assert_eq!(
        result["checkpoint"]["roles"][3]["assignment_revision"], 3,
        "{result}"
    );
    assert_eq!(result["checkpoint"]["phase"], "completed", "{result}");
    assert_eq!(result["accepted"], true, "{result}");
    assert_eq!(
        result["checkpoint"]["roles"][3]["caller"]["attempt_id"], "d-2",
        "{result}"
    );
}
#[test]
fn actual_normal_owned_connected_operator_rework_wrong_edge_checkpoint_sequence_and_eof_refuse() {
    for fault in 21..=24 {
        let result = normal_case(true, fault);
        assert_eq!(result["operator_sent"], true, "fault={fault} {result}");
        assert!(!result["error"].is_null(), "fault={fault} {result}");
        assert_eq!(result["admissions_spent"], 3, "fault={fault} {result}");
        assert_eq!(
            result["admit_invocations"],
            json!([1, 1, 1, 0]),
            "fault={fault} {result}"
        );
        assert_eq!(
            result["original_verifier_no_execution"], true,
            "fault={fault} {result}"
        );
        assert_eq!(result["selection_stages"], 0, "fault={fault} {result}");
    }
}
fn assert_connected_refusal(fault: u64) {
    let result = normal_case(true, fault);
    if fault == 32 {
        assert_eq!(
            result["operator_sent"], false,
            "pool gate must precede IPC: {result}"
        );
        assert_eq!(
            result["error"], "team_controller_selection_busy",
            "reaped-pool gate not reached: {result}"
        );
        assert_eq!(result["original_verifier_no_execution"], true, "{result}");
    } else {
        assert_eq!(
            result["operator_sent"], true,
            "operator IPC was not reached: fault={fault} {result}"
        );
    }
    assert_eq!(
        result["claimed_callback"], true,
        "original admission callback was not reached: fault={fault} {result}"
    );
    let target = match fault {
        33 => Some("source-loss-before-t-stage"),
        40 => Some("after-k-bind"),
        41 => Some("after-k-declare"),
        42 => Some("before-k-bind"),
        43 => Some("after-t-confirm-before-replacement-reserve"),
        44 => Some("before-t-stage"),
        45 => Some("historical-confirmation-unavailable"),
        46 => Some("source-loss-after-k-bind"),
        47 => Some("k-bind-refused"),
        48 => Some("source-loss-before-t-confirm"),
        _ => None,
    };
    if let Some(target) = target {
        let rows = result["boundaries"].as_array().unwrap();
        assert!(
            rows.iter().any(|r| r["name"] == target),
            "named target {target} not reached: fault={fault} {result}"
        );
        for (i, row) in rows.iter().enumerate() {
            assert_eq!(row["step"], i + 1);
        }
    }
    assert!(!result["error"].is_null(), "fault={fault} {result}");
    assert_eq!(result["admissions_spent"], 3, "fault={fault} {result}");
    assert_eq!(
        result["admit_invocations"],
        json!([1, 1, 1, 0]),
        "fault={fault} {result}"
    );
    assert_eq!(
        result["reserve_invocations"],
        json!([1, 1, 1, 1]),
        "fault={fault} {result}"
    );
    assert_eq!(result["cleanup"]["joined"], true, "fault={fault} {result}");
    if (40..=44).contains(&fault) {
        assert_eq!(
            result["selection_stop_closed"], true,
            "original IPC stop was not witnessed: fault={fault} {result}"
        );
    }
    eprintln!(
        "ARC0038_CONNECTED_BOUNDARY {}",
        json!({"fault":fault,"target":target,"boundaries":result["boundaries"],"operator_sent":result["operator_sent"],"selection_stop_closed":result["selection_stop_closed"],"error":result["error"],"cleanup":result["cleanup"],"admissions_spent":result["admissions_spent"]})
    );
    if fault == 43 {
        assert_ne!(
            result["checkpoint"]["plan_ref"], result["original_handle"]["plan_ref"],
            "{result}"
        );
    } else if fault >= 40 && fault != 44 {
        assert!(!result["pending"].is_null(), "fault={fault} {result}");
    } else {
        assert_eq!(result["selection_stages"], 0, "fault={fault} {result}");
    }
}
macro_rules! connected_boundary_test {
    ($name:ident, $fault:literal) => {
        #[test]
        fn $name() {
            assert_connected_refusal($fault);
        }
    };
}
connected_boundary_test!(actual_normal_owned_connected_boundary_held_dispatch, 30);
connected_boundary_test!(actual_normal_owned_connected_boundary_closed_gate, 31);
connected_boundary_test!(actual_normal_owned_connected_boundary_reaped_pool, 32);
connected_boundary_test!(
    actual_normal_owned_connected_boundary_source_before_stage,
    33
);
connected_boundary_test!(actual_normal_owned_connected_boundary_after_k_bind, 40);
connected_boundary_test!(actual_normal_owned_connected_boundary_after_k_declare, 41);
connected_boundary_test!(actual_normal_owned_connected_boundary_before_k_bind, 42);
connected_boundary_test!(actual_normal_owned_connected_boundary_after_t_confirm, 43);
connected_boundary_test!(actual_normal_owned_connected_boundary_before_t_stage, 44);
connected_boundary_test!(actual_normal_owned_connected_boundary_history_loss, 45);
connected_boundary_test!(actual_normal_owned_connected_boundary_source_loss, 46);
connected_boundary_test!(actual_normal_owned_connected_boundary_k_failure, 47);
connected_boundary_test!(
    actual_normal_owned_connected_boundary_source_before_confirm,
    48
);
#[test]
fn actual_normal_owned_four_role_program_reaches_explicit_human_service() {
    let result = normal_case(true, 0);
    assert_eq!(result["error"], Value::Null, "{result}");
    assert_eq!(result["contributions"], 2);
    assert_eq!(result["candidate"], true);
    assert_eq!(result["decisions"], 2);
    assert_eq!(result["accepted"], true);
    assert_eq!(result["overlap"], true);
    assert_eq!(result["first_result_while_sibling_held"], true);
    assert_eq!(result["cleanup"]["unknown"], false);
    assert_eq!(result["cleanup"]["joined"], true);
    assert_eq!(result["cleanup"]["ledger_calls"], 0);
    assert_eq!(result["checkpoint"]["phase"], "completed", "{result}");
    assert_eq!(result["checkpoint"]["stop_requested"], false);
    assert_eq!(result["status"]["owner"], "lost");
    assert_eq!(result["status"]["effective_phase"], "completed");
    for role in result["checkpoint"]["roles"].as_array().unwrap() {
        assert!(!role["evidence_refs"].as_array().unwrap().is_empty());
        for evidence in role["evidence_refs"].as_array().unwrap() {
            assert!(result["k_evidence"].as_array().unwrap().contains(evidence));
        }
        if let Some(consumption) = result["k_consumptions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["caller"] == role["caller"])
        {
            assert_eq!(role["consumption_ref"], consumption["reference"]);
        }
        for (field, operation) in [
            ("verification_ref", "verify"),
            ("human_decision_ref", "human_decision"),
        ] {
            if !role[field].is_null() {
                assert!(
                    result["k_decisions"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|d| d["operation"] == operation && d["reference"] == role[field])
                );
            }
        }
    }
    let composer = &result["checkpoint"]["roles"][2];
    assert!(!composer["verification_ref"].is_null());
    assert!(!composer["human_decision_ref"].is_null());
    assert!(!result["checkpoint"]["composition_vector_ref"].is_null());
    let events = result["materials"].as_array().unwrap();
    assert!(
        events
            .iter()
            .any(|e| e["delivery"] == "received" && e["receives"].as_u64().is_some_and(|n| n >= 1)),
        "actual J delivery required: {result}"
    );
    assert!(
        events
            .iter()
            .any(|e| e["event"] == "SiblingResult" && e["rows"] == 4),
        "actual sibling material attempt required: {result}"
    );
    assert!(events.iter().all(|e| e["delivery"] != "not-installed"));
    assert!(
        events.iter().any(|e| e["error"] == "storage_limit"),
        "actual conservative J capacity refusal expected: {result}"
    );
    for event in events {
        eprintln!(
            "ARC0038_J_MATERIAL event={} delivery={} error={} receives={} before={} after={}",
            event["event"],
            event["delivery"],
            event["error"],
            event["receives"],
            event["before"],
            event["after"]
        );
    }
    assert!(
        events.iter().any(|e| e["event"] == "Terminal"
            && e["verification_refs"].as_u64().is_some_and(|n| n > 0)
            && e["human_refs"].as_u64().is_some_and(|n| n > 0)),
        "actual current decision refs required: {result}"
    );
}
#[test]
fn actual_normal_owned_missing_operator_approval_stops_before_composition() {
    let result = normal_case(false, 0);
    assert_eq!(
        result["error"], "team_controller_review_required",
        "{result}"
    );
    assert_eq!(result["contributions"], 0);
    assert_eq!(result["candidate"], false);
    assert_eq!(result["decisions"], 0);
    assert_ne!(result["checkpoint"]["phase"], "completed");
    assert_eq!(result["cleanup"]["unknown"], false);
    assert_eq!(result["slots"][2]["admitted"], false);
    assert_eq!(result["slots"][2]["terminal"], true);
    assert_eq!(result["slots"][3]["reserved"], false);
}
#[test]
fn actual_normal_owned_lost_ack_imports_original_key_without_duplicate() {
    let result = normal_case(true, 1);
    assert_eq!(result["error"], Value::Null, "{result}");
    assert_eq!(result["accepted"], true);
    assert_eq!(result["admit_invocations"], json!([1, 1, 1, 1]));
}
#[test]
fn actual_normal_owned_source_epoch_revoked_after_claim_invokes_no_admit() {
    let result = normal_case(true, 2);
    assert_eq!(
        result["error"], "team_controller_native_unknown",
        "{result}"
    );
    assert_eq!(result["admit_invocations"], json!([0, 0, 0, 0]));
    assert_ne!(result["checkpoint"]["phase"], "completed");
    assert_eq!(
        result["claimed_callback"], true,
        "must reach the actual post-claim callback: {result}"
    );
    assert_eq!(result["admissions_spent"], 1, "{result}");
}
#[test]
fn actual_normal_owned_consent_revoked_after_claim_invokes_no_admit() {
    let result = normal_case(true, 3);
    assert_eq!(
        result["error"], "team_controller_native_unknown",
        "{result}"
    );
    assert_eq!(result["admit_invocations"], json!([0, 0, 0, 0]));
    assert_ne!(result["checkpoint"]["phase"], "completed");
    assert_eq!(
        result["claimed_callback"], true,
        "must reach the actual post-claim callback: {result}"
    );
    assert_eq!(result["admissions_spent"], 1, "{result}");
}
#[test]
fn actual_normal_owned_remaining_budget_refuses_without_resetting_horizon() {
    let result = normal_case(true, 4);
    assert_eq!(result["error"], "team_controller_deadline", "{result}");
    assert_eq!(result["admit_invocations"], json!([0, 0, 0, 0]));
}
#[test]
fn actual_normal_owned_ipc_stop_preempts_reporting_and_joins_workers() {
    let result = normal_case(true, 5);
    assert_eq!(result["parent_stop_sent"], true, "{result}");
    // IPC stop can race an actual K read/import. Its aborted proof remains
    // unknown, not an inferred native termination or a successful completion.
    assert!(
        matches!(
            result["error"].as_str(),
            Some("team_controller_stopped" | "team_controller_native_unknown")
        ),
        "{result}"
    );
    assert_ne!(result["checkpoint"]["phase"], "completed");
    assert_eq!(result["accepted"], false);
    assert_eq!(result["cleanup"]["joined"], true);
    assert_eq!(result["cleanup"]["ledger_calls"], 40);
    assert!(
        result["stop_elapsed_ms"].as_u64().unwrap() >= 5000,
        "native wait must outlive the old host kill: {result}"
    );
    let ledger = result["cleanup"]["ledger"].as_array().unwrap();
    assert_eq!(ledger[25], "GlobalEvidenceWait");
    assert_eq!(ledger[26], "Inspect(0)");
    assert_eq!(ledger[39], "FinalPublication");
    eprintln!(
        "ARC0038_HOST_STOP elapsed_ms={} cleanup={}",
        result["stop_elapsed_ms"], result["cleanup"]
    );
    for count in result["admit_invocations"].as_array().unwrap() {
        assert!(count.as_u64().unwrap() <= 1);
    }
}

#[test]
fn actual_normal_owned_provider_tuple_mismatch_never_claims_or_invokes_admit() {
    for fault in 6..=8 {
        let result = normal_case(true, fault);
        assert_eq!(result["error"], "team_controller_binding", "{result}");
        assert_eq!(result["admit_invocations"], json!([0, 0, 0, 0]));
        assert_eq!(result["claimed_callback"], false);
        assert_eq!(result["admissions_spent"], 0);
        assert_eq!(result["pending"], Value::Null);
        for role in result["checkpoint"]["roles"].as_array().unwrap() {
            assert!(role["operations"]["admit"].is_null(), "{result}");
        }
        assert_ne!(result["checkpoint"]["phase"], "completed");
    }
}

#[test]
fn actual_normal_owned_cleanup_setup_failures_still_join_workers_and_reporting() {
    for fault in 9..=12 {
        let result = normal_case(true, fault);
        assert_eq!(result["parent_stop_sent"], true, "{result}");
        assert_eq!(result["cleanup"]["joined"], true, "{result}");
        assert_eq!(result["cleanup"]["unknown"], true, "{result}");
        assert_eq!(result["cleanup"]["ledger_calls"], 0);
        assert_eq!(result["accepted"], false);
        assert!(
            result["stop_elapsed_ms"].as_u64().unwrap() < 5000,
            "setup failure must still use the shared two-second join: {result}"
        );
        assert_ne!(result["checkpoint"]["phase"], "completed");
        assert!(
            result["slots"]
                .as_array()
                .unwrap()
                .iter()
                .any(|s| s["terminal"] == false),
            "local exits are not native termination proof: {result}"
        );
    }
}

#[test]
fn reporting_lane_retained_caller_loses_current_inventory_after_worker_publication() {
    let mut f = Flow::new();
    let root = f.d.f.dir.path();
    write_owned(
        &root.join("normal-builds.json"),
        &json!({"a":rf("djinn"),"b":rf("djinn"),"c":rf("djinn"),"d":rf("djinn")}),
    );
    write_owned(
        &root.join("normal-operator.json"),
        &json!({"commands":[],"fault":0}),
    );
    f.d.initialize();
    approvals::Record::enroll(f.d.f.dir.path(), &f.d.disk.catalog().unwrap()).unwrap();
    f.declare("a");
    let query = encode(&ProgressQuery {
        contract: CONTRACT.into(),
        authority_id: "authority".into(),
        batch_ref: f.d.f.batch.batch_ref.clone(),
        now_unix_ms: 10,
        max_age_ms: 240000,
    })
    .unwrap();
    let retained = {
        let budget = EffectBudget::new(
            Instant::now() + Duration::from_secs(3),
            Arc::new(AtomicBool::new(false)),
        )
        .unwrap();
        let (_, retained) = Selected::restore(
            f.d.f.dir.path(),
            f.d.f.selected_domain.member().unwrap(),
            Some(&budget),
        )
        .unwrap();
        let guard = budget.guard(f.d.f.dir.path()).unwrap();
        let snapshot = crate::coordination::native::reporting_snapshot_with_guard(
            f.d.f.dir.path(),
            &query,
            &guard,
            retained.caller(),
        )
        .unwrap();
        assert!(snapshot.valid_at(10));
        budget.check().unwrap();
        retained
    };
    f.declare("b"); // actual K publication updates its independent durable inventory
    {
        // A new read observation, not an extension of the publication's budget.
        let budget = EffectBudget::new(
            Instant::now() + Duration::from_secs(3),
            Arc::new(AtomicBool::new(false)),
        )
        .unwrap();
        let guard = budget.guard(f.d.f.dir.path()).unwrap();
        let stale = crate::coordination::native::reporting_snapshot_with_guard(
            f.d.f.dir.path(),
            &query,
            &guard,
            retained.caller(),
        )
        .unwrap();
        assert!(
            !stale.valid_at(10),
            "retaining a caller is not fresh reporting readiness"
        );
        budget.check().unwrap();
    }
    let budget = EffectBudget::new(
        Instant::now() + Duration::from_secs(3),
        Arc::new(AtomicBool::new(false)),
    )
    .unwrap();
    let (_, fresh) = Selected::restore(
        f.d.f.dir.path(),
        f.d.f.selected_domain.member().unwrap(),
        Some(&budget),
    )
    .unwrap();
    let guard = budget.guard(f.d.f.dir.path()).unwrap();
    let current = crate::coordination::native::reporting_snapshot_with_guard(
        f.d.f.dir.path(),
        &query,
        &guard,
        fresh.caller(),
    )
    .unwrap();
    assert!(current.valid_at(10));
    assert_eq!(current.basis().rows.len(), 4);
    budget.check().unwrap();
    eprintln!(
        "ARC0038_J_REFRESH retained_current=false independently_restored_current=true rows=4"
    );
}
